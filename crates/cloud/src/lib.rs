//! AWS hunting orchestration: AZ mapping, cluster placement groups,
//! concurrent probe fleet launch, keep/kill selection and cost guardrails.
//!
//! All EC2 calls go through the [`Ec2Api`] trait so the fleet logic can be
//! unit tested against a mock; [`AwsEc2`] is the real implementation on
//! top of `aws-sdk-ec2`.

use std::collections::HashSet;

use aws_sdk_ec2::error::ProvideErrorMetadata;
use base64::Engine as _;
use tracing::{info, warn};

/// Embedded UserData template (`scripts/user_data.sh.tmpl`).
const USER_DATA_TMPL: &str = include_str!("../../../scripts/user_data.sh.tmpl");
/// Embedded tuning script inlined into the UserData template.
const TUNE_OS_SH: &str = include_str!("../../../scripts/tune_os.sh");

/// Errors produced by the cloud orchestration layer.
#[derive(Debug, thiserror::Error)]
pub enum CloudError {
    /// An EC2 API call failed.
    #[error("ec2 error: {0}")]
    Ec2(String),
    /// EC2 had no capacity for the requested instance type.
    #[error("insufficient capacity for {0}")]
    InsufficientCapacity(String),
    /// A guardrail stopped the operation before it reached AWS.
    #[error("guardrail violation: {0}")]
    Guardrail(String),
}

/// Availability zone name to account-independent zone id mapping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AzMapping {
    /// Zone name as seen by this account (for example `ap-northeast-1a`).
    pub zone_name: String,
    /// Global zone id (for example `apne1-az4`).
    pub zone_id: String,
}

/// EC2 instance lifecycle state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstanceState {
    /// The instance is starting up.
    Pending,
    /// The instance is running.
    Running,
    /// The instance is being terminated.
    ShuttingDown,
    /// The instance is terminated.
    Terminated,
    /// The instance is being stopped.
    Stopping,
    /// The instance is stopped.
    Stopped,
    /// A state name this crate does not model explicitly.
    Other(String),
}

impl InstanceState {
    /// Parses a kebab-case EC2 state name (`pending`, `running`,
    /// `shutting-down`, `terminated`, `stopping`, `stopped`); any other
    /// name is preserved as [`InstanceState::Other`].
    #[must_use]
    pub fn from_name(name: &str) -> Self {
        match name {
            "pending" => Self::Pending,
            "running" => Self::Running,
            "shutting-down" => Self::ShuttingDown,
            "terminated" => Self::Terminated,
            "stopping" => Self::Stopping,
            "stopped" => Self::Stopped,
            other => Self::Other(other.to_string()),
        }
    }

    /// True once the instance is fully terminated.
    #[must_use]
    pub const fn is_terminated(&self) -> bool {
        matches!(self, Self::Terminated)
    }

    /// True for every state that is neither [`InstanceState::Terminated`]
    /// nor [`InstanceState::ShuttingDown`]. Unknown states count as alive
    /// so cost guardrails stay conservative.
    #[must_use]
    pub const fn is_alive(&self) -> bool {
        !matches!(self, Self::Terminated | Self::ShuttingDown)
    }
}

impl core::fmt::Display for InstanceState {
    /// Writes the kebab-case EC2 state name (the raw string for
    /// [`InstanceState::Other`]).
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let name = match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::ShuttingDown => "shutting-down",
            Self::Terminated => "terminated",
            Self::Stopping => "stopping",
            Self::Stopped => "stopped",
            Self::Other(name) => name.as_str(),
        };
        f.write_str(name)
    }
}

/// A launched (or discovered) probe instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstanceInfo {
    /// EC2 instance id.
    pub instance_id: String,
    /// EC2 instance type string.
    pub instance_type: String,
    /// Placement group the instance runs in, when any.
    pub placement_group: Option<String>,
    /// Instance lifecycle state.
    pub state: InstanceState,
}

/// Per-launch request handed to the EC2 API.
#[derive(Debug, Clone)]
pub struct LaunchRequest {
    /// AMI id to boot.
    pub ami_id: String,
    /// Instance type string (for example `c7i.xlarge`).
    pub instance_type: String,
    /// Number of instances to start.
    pub count: u32,
    /// Subnet to launch into.
    pub subnet_id: String,
    /// Security group id.
    pub security_group_id: String,
    /// Optional SSH key pair name.
    pub key_name: Option<String>,
    /// Cluster placement group name.
    pub placement_group: String,
    /// Base64-encoded UserData.
    pub user_data_b64: String,
    /// Wave tag value.
    pub wave: String,
    /// When set, EC2 validates the request without launching.
    pub dry_run: bool,
}

/// Minimal EC2 surface required by the fleet manager.
pub trait Ec2Api {
    /// Lists zone name to zone id mappings for the region.
    fn describe_az_mappings(
        &self,
    ) -> impl Future<Output = Result<Vec<AzMapping>, CloudError>> + Send;
    /// Creates a cluster placement group if it does not already exist.
    fn ensure_placement_group(
        &self,
        name: &str,
    ) -> impl Future<Output = Result<(), CloudError>> + Send;
    /// Launches instances, returning their ids.
    fn run_instances(
        &self,
        request: &LaunchRequest,
    ) -> impl Future<Output = Result<Vec<String>, CloudError>> + Send;
    /// Terminates the given instances.
    fn terminate_instances(
        &self,
        ids: &[String],
    ) -> impl Future<Output = Result<(), CloudError>> + Send;
    /// Lists instances tagged with the given wave label.
    fn instances_by_wave(
        &self,
        wave: &str,
    ) -> impl Future<Output = Result<Vec<InstanceInfo>, CloudError>> + Send;
}

/// Inputs rendered into the EC2 UserData template.
#[derive(Debug, Clone)]
pub struct UserDataSpec<'a> {
    /// HTTPS/S3 URL the instances download the agent binary from.
    pub agent_url: &'a str,
    /// Collector `host:port` as reachable from EC2.
    pub collector_addr: &'a str,
    /// Hunting wave label.
    pub wave: &'a str,
    /// TOML document with the `[[targets]]` array for hunter-agent.
    pub targets_toml: &'a str,
    /// Expected SHA-256 of the agent binary; empty skips verification.
    pub agent_sha256: &'a str,
    /// Bearer token for collector uploads; empty disables auth.
    pub collector_token: &'a str,
}

/// Renders the UserData script from the embedded template and encodes it
/// as base64 for `RunInstances`.
#[must_use]
pub fn render_user_data(spec: &UserDataSpec<'_>) -> String {
    let script = USER_DATA_TMPL
        .replace("__TUNE_OS__", TUNE_OS_SH)
        .replace("__AGENT_URL__", spec.agent_url)
        .replace("__AGENT_SHA256__", spec.agent_sha256)
        .replace("__TARGETS_TOML__", spec.targets_toml)
        .replace("__COLLECTOR_ADDR__", spec.collector_addr)
        .replace("__COLLECTOR_TOKEN__", spec.collector_token)
        .replace("__WAVE__", spec.wave);
    base64::engine::general_purpose::STANDARD.encode(script)
}

/// Fleet-level launch specification for one hunting wave.
#[derive(Debug, Clone)]
pub struct FleetSpec {
    /// Wave label used for tagging and placement group names.
    pub wave: String,
    /// Candidate instance types; each gets its own placement group.
    pub instance_types: Vec<String>,
    /// Instances launched per type.
    pub count_per_type: u32,
    /// AMI id for probe instances.
    pub ami_id: String,
    /// Subnet id.
    pub subnet_id: String,
    /// Security group id.
    pub security_group_id: String,
    /// Optional SSH key pair name.
    pub key_name: Option<String>,
    /// Base64-encoded UserData.
    pub user_data_b64: String,
    /// Global instance count ceiling (cost guardrail).
    pub max_instances: u32,
    /// Validate with EC2 without launching.
    pub dry_run: bool,
}

/// Placement group name for a wave/instance-type pair.
#[must_use]
pub fn placement_group_name(wave: &str, instance_type: &str) -> String {
    format!("hft-hunter-{wave}-{}", instance_type.replace('.', "-"))
}

/// Orchestrates probe fleets on top of any [`Ec2Api`] implementation.
#[derive(Debug)]
pub struct FleetManager<E> {
    api: E,
}

impl<E: Ec2Api> FleetManager<E> {
    /// Wraps an EC2 API implementation.
    pub const fn new(api: E) -> Self {
        Self { api }
    }

    /// Returns the AZ name/id mappings of the region.
    pub async fn az_mappings(&self) -> Result<Vec<AzMapping>, CloudError> {
        self.api.describe_az_mappings().await
    }

    /// Launches one hunting wave: a dedicated cluster placement group per
    /// candidate instance type. Capacity shortfalls for a single type are
    /// tolerated (logged and skipped) so one sold-out type never aborts
    /// the whole wave.
    pub async fn launch_wave(&self, spec: &FleetSpec) -> Result<Vec<String>, CloudError> {
        let type_count = u32::try_from(spec.instance_types.len()).unwrap_or(u32::MAX);
        let requested = spec.count_per_type.checked_mul(type_count).ok_or_else(|| {
            CloudError::Guardrail(format!(
                "requested instance count overflows: {} per type across {} types",
                spec.count_per_type,
                spec.instance_types.len()
            ))
        })?;
        if requested > spec.max_instances {
            return Err(CloudError::Guardrail(format!(
                "requested {requested} instances exceeds max_instances {}",
                spec.max_instances
            )));
        }

        let mut launched = Vec::new();
        for instance_type in &spec.instance_types {
            let pg = placement_group_name(&spec.wave, instance_type);
            self.api.ensure_placement_group(&pg).await?;
            let request = LaunchRequest {
                ami_id: spec.ami_id.clone(),
                instance_type: instance_type.clone(),
                count: spec.count_per_type,
                subnet_id: spec.subnet_id.clone(),
                security_group_id: spec.security_group_id.clone(),
                key_name: spec.key_name.clone(),
                placement_group: pg,
                user_data_b64: spec.user_data_b64.clone(),
                wave: spec.wave.clone(),
                dry_run: spec.dry_run,
            };
            match self.api.run_instances(&request).await {
                Ok(ids) => {
                    info!(instance_type, count = ids.len(), "launched");
                    launched.extend(ids);
                }
                Err(CloudError::InsufficientCapacity(t)) => {
                    warn!(instance_type = %t, "insufficient capacity; skipping type");
                }
                Err(e) => return Err(e),
            }
        }
        Ok(launched)
    }

    /// Lists the instances of a wave.
    pub async fn wave_status(&self, wave: &str) -> Result<Vec<InstanceInfo>, CloudError> {
        self.api.instances_by_wave(wave).await
    }

    /// Terminates every instance of a wave.
    pub async fn terminate_wave(&self, wave: &str) -> Result<usize, CloudError> {
        let instances = self.api.instances_by_wave(wave).await?;
        let ids: Vec<String> = instances
            .into_iter()
            .filter(|i| !i.state.is_terminated())
            .map(|i| i.instance_id)
            .collect();
        if !ids.is_empty() {
            self.api.terminate_instances(&ids).await?;
        }
        Ok(ids.len())
    }

    /// Keep-the-winners step: terminates every wave instance whose id is
    /// not in `keep`, returning the number of terminated losers.
    pub async fn keep_only(&self, wave: &str, keep: &[String]) -> Result<usize, CloudError> {
        let keep_set: HashSet<&str> = keep.iter().map(String::as_str).collect();
        let instances = self.api.instances_by_wave(wave).await?;
        let losers: Vec<String> = instances
            .into_iter()
            .filter(|i| !i.state.is_terminated() && !keep_set.contains(i.instance_id.as_str()))
            .map(|i| i.instance_id)
            .collect();
        if !losers.is_empty() {
            self.api.terminate_instances(&losers).await?;
        }
        Ok(losers.len())
    }

    /// Rack-hunting refinement step: launches `count` more instances of
    /// `instance_type` into an existing (winner) placement group so the
    /// next round can re-test inside the best rack neighbourhood.
    ///
    /// The `max_instances` guardrail is enforced against the instances
    /// currently alive in the wave.
    pub async fn expand_group(
        &self,
        spec: &FleetSpec,
        instance_type: &str,
        placement_group: &str,
        count: u32,
    ) -> Result<Vec<String>, CloudError> {
        let alive = self
            .api
            .instances_by_wave(&spec.wave)
            .await?
            .into_iter()
            .filter(|i| i.state.is_alive())
            .count();
        let alive = u32::try_from(alive).unwrap_or(u32::MAX);
        if alive.saturating_add(count) > spec.max_instances {
            return Err(CloudError::Guardrail(format!(
                "expanding by {count} would exceed max_instances {} ({alive} alive)",
                spec.max_instances
            )));
        }
        let request = LaunchRequest {
            ami_id: spec.ami_id.clone(),
            instance_type: instance_type.to_string(),
            count,
            subnet_id: spec.subnet_id.clone(),
            security_group_id: spec.security_group_id.clone(),
            key_name: spec.key_name.clone(),
            placement_group: placement_group.to_string(),
            user_data_b64: spec.user_data_b64.clone(),
            wave: spec.wave.clone(),
            dry_run: spec.dry_run,
        };
        match self.api.run_instances(&request).await {
            Ok(ids) => {
                info!(instance_type, placement_group, count = ids.len(), "expanded winner group");
                Ok(ids)
            }
            Err(CloudError::InsufficientCapacity(t)) => {
                warn!(instance_type = %t, placement_group, "insufficient capacity; group not expanded");
                Ok(Vec::new())
            }
            Err(e) => Err(e),
        }
    }
}

/// Real EC2 implementation backed by `aws-sdk-ec2`.
#[derive(Debug, Clone)]
pub struct AwsEc2 {
    client: aws_sdk_ec2::Client,
}

impl AwsEc2 {
    /// Loads AWS configuration from the environment for `region`.
    pub async fn new(region: Option<String>) -> Self {
        let mut loader = aws_config::defaults(aws_config::BehaviorVersion::latest());
        if let Some(region) = region {
            loader = loader.region(aws_sdk_ec2::config::Region::new(region));
        }
        let config = loader.load().await;
        Self { client: aws_sdk_ec2::Client::new(&config) }
    }
}

/// Classifies a failed `RunInstances` call using the structured error code
/// exposed by the SDK metadata.
///
/// A `DryRunOperation` code on a dry-run request means EC2 validated the
/// request without launching, so it maps to `Ok` with no instance ids.
fn classify_run_error<E>(
    instance_type: &str,
    dry_run: bool,
    err: E,
) -> Result<Vec<String>, CloudError>
where
    E: ProvideErrorMetadata + std::fmt::Debug,
{
    match err.code() {
        Some("InsufficientInstanceCapacity") => {
            Err(CloudError::InsufficientCapacity(instance_type.to_string()))
        }
        Some("DryRunOperation") if dry_run => {
            info!(instance_type, "dry run validated the launch request; nothing launched");
            Ok(Vec::new())
        }
        _ => Err(CloudError::Ec2(format!("{err:?}"))),
    }
}

impl Ec2Api for AwsEc2 {
    async fn describe_az_mappings(&self) -> Result<Vec<AzMapping>, CloudError> {
        let output = self
            .client
            .describe_availability_zones()
            .send()
            .await
            .map_err(|e| CloudError::Ec2(format!("{e:?}")))?;
        Ok(output
            .availability_zones()
            .iter()
            .filter_map(|az| {
                Some(AzMapping {
                    zone_name: az.zone_name()?.to_string(),
                    zone_id: az.zone_id()?.to_string(),
                })
            })
            .collect())
    }

    async fn ensure_placement_group(&self, name: &str) -> Result<(), CloudError> {
        let result = self
            .client
            .create_placement_group()
            .group_name(name)
            .strategy(aws_sdk_ec2::types::PlacementStrategy::Cluster)
            .send()
            .await;
        match result {
            Ok(_) => Ok(()),
            Err(e) if e.code() == Some("InvalidPlacementGroup.Duplicate") => Ok(()),
            Err(e) => Err(CloudError::Ec2(format!("{e:?}"))),
        }
    }

    async fn run_instances(&self, request: &LaunchRequest) -> Result<Vec<String>, CloudError> {
        let tags = aws_sdk_ec2::types::TagSpecification::builder()
            .resource_type(aws_sdk_ec2::types::ResourceType::Instance)
            .tags(
                aws_sdk_ec2::types::Tag::builder()
                    .key("hft-hunter:wave")
                    .value(&request.wave)
                    .build(),
            )
            .tags(aws_sdk_ec2::types::Tag::builder().key("hft-hunter:role").value("probe").build())
            .build();
        let mut builder = self
            .client
            .run_instances()
            .image_id(&request.ami_id)
            .instance_type(aws_sdk_ec2::types::InstanceType::from(request.instance_type.as_str()))
            .min_count(1)
            .max_count(i32::try_from(request.count).unwrap_or(1))
            .subnet_id(&request.subnet_id)
            .security_group_ids(&request.security_group_id)
            .user_data(&request.user_data_b64)
            .placement(
                aws_sdk_ec2::types::Placement::builder()
                    .group_name(&request.placement_group)
                    .build(),
            )
            .tag_specifications(tags)
            .dry_run(request.dry_run);
        if let Some(key) = &request.key_name {
            builder = builder.key_name(key);
        }
        let output = match builder.send().await {
            Ok(output) => output,
            Err(e) => return classify_run_error(&request.instance_type, request.dry_run, e),
        };
        Ok(output
            .instances()
            .iter()
            .filter_map(|i| i.instance_id().map(ToString::to_string))
            .collect())
    }

    async fn terminate_instances(&self, ids: &[String]) -> Result<(), CloudError> {
        self.client
            .terminate_instances()
            .set_instance_ids(Some(ids.to_vec()))
            .send()
            .await
            .map_err(|e| CloudError::Ec2(format!("{e:?}")))?;
        Ok(())
    }

    async fn instances_by_wave(&self, wave: &str) -> Result<Vec<InstanceInfo>, CloudError> {
        let output = self
            .client
            .describe_instances()
            .filters(
                aws_sdk_ec2::types::Filter::builder()
                    .name("tag:hft-hunter:wave")
                    .values(wave)
                    .build(),
            )
            .send()
            .await
            .map_err(|e| CloudError::Ec2(format!("{e:?}")))?;
        let mut instances = Vec::new();
        for reservation in output.reservations() {
            for instance in reservation.instances() {
                instances.push(InstanceInfo {
                    instance_id: instance.instance_id().unwrap_or_default().to_string(),
                    instance_type: instance
                        .instance_type()
                        .map(|t| t.as_str().to_string())
                        .unwrap_or_default(),
                    placement_group: instance
                        .placement()
                        .and_then(|p| p.group_name())
                        .map(ToString::to_string),
                    // When the SDK reports no state, keep the instance as an
                    // unknown-but-alive `Other` so guardrails stay conservative.
                    state: instance.state().and_then(|s| s.name()).map_or_else(
                        || InstanceState::Other("unknown".to_string()),
                        |n| InstanceState::from_name(n.as_str()),
                    ),
                });
            }
        }
        Ok(instances)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    #[derive(Debug, Default)]
    struct MockEc2 {
        placement_groups: Mutex<Vec<String>>,
        instances: Mutex<Vec<InstanceInfo>>,
        capacity_out: Option<String>,
    }

    impl Ec2Api for &MockEc2 {
        async fn describe_az_mappings(&self) -> Result<Vec<AzMapping>, CloudError> {
            Ok(vec![AzMapping {
                zone_name: "ap-northeast-1a".to_string(),
                zone_id: "apne1-az4".to_string(),
            }])
        }

        async fn ensure_placement_group(&self, name: &str) -> Result<(), CloudError> {
            if let Ok(mut groups) = self.placement_groups.lock() {
                groups.push(name.to_string());
            }
            Ok(())
        }

        async fn run_instances(&self, request: &LaunchRequest) -> Result<Vec<String>, CloudError> {
            if self.capacity_out.as_deref() == Some(request.instance_type.as_str()) {
                return Err(CloudError::InsufficientCapacity(request.instance_type.clone()));
            }
            let mut ids = Vec::new();
            if let Ok(mut instances) = self.instances.lock() {
                for i in 0..request.count {
                    let id = format!("i-{}-{i}", request.instance_type.replace('.', ""));
                    instances.push(InstanceInfo {
                        instance_id: id.clone(),
                        instance_type: request.instance_type.clone(),
                        placement_group: Some(request.placement_group.clone()),
                        state: InstanceState::Running,
                    });
                    ids.push(id);
                }
            }
            Ok(ids)
        }

        async fn terminate_instances(&self, ids: &[String]) -> Result<(), CloudError> {
            if let Ok(mut instances) = self.instances.lock() {
                for instance in instances.iter_mut() {
                    if ids.contains(&instance.instance_id) {
                        instance.state = InstanceState::Terminated;
                    }
                }
            }
            Ok(())
        }

        async fn instances_by_wave(&self, _wave: &str) -> Result<Vec<InstanceInfo>, CloudError> {
            Ok(self.instances.lock().map(|i| i.clone()).unwrap_or_default())
        }
    }

    fn spec(types: &[&str], count: u32, max: u32) -> FleetSpec {
        let user_data = UserDataSpec {
            agent_url: "http://x/agent",
            collector_addr: "10.0.0.1:9900",
            wave: "w1",
            targets_toml: "[[targets]]\nname = \"t\"",
            agent_sha256: "",
            collector_token: "",
        };
        FleetSpec {
            wave: "w1".to_string(),
            instance_types: types.iter().map(ToString::to_string).collect(),
            count_per_type: count,
            ami_id: "ami-1".to_string(),
            subnet_id: "subnet-1".to_string(),
            security_group_id: "sg-1".to_string(),
            key_name: None,
            user_data_b64: render_user_data(&user_data),
            max_instances: max,
            dry_run: false,
        }
    }

    #[tokio::test]
    async fn launch_creates_pg_per_type() -> Result<(), CloudError> {
        let mock = MockEc2::default();
        let fleet = FleetManager::new(&mock);
        let ids = fleet.launch_wave(&spec(&["c7i.xlarge", "c6in.xlarge"], 3, 10)).await?;
        assert_eq!(ids.len(), 6);
        let groups = mock.placement_groups.lock().map(|g| g.clone()).unwrap_or_default();
        assert_eq!(groups.len(), 2);
        assert!(groups.contains(&"hft-hunter-w1-c7i-xlarge".to_string()));
        Ok(())
    }

    #[tokio::test]
    async fn guardrail_blocks_oversized_wave() {
        let mock = MockEc2::default();
        let fleet = FleetManager::new(&mock);
        let result = fleet.launch_wave(&spec(&["c7i.xlarge"], 100, 10)).await;
        assert!(matches!(result, Err(CloudError::Guardrail(_))));
    }

    #[tokio::test]
    async fn guardrail_blocks_overflowing_request() {
        let mock = MockEc2::default();
        let fleet = FleetManager::new(&mock);
        let result =
            fleet.launch_wave(&spec(&["c7i.xlarge", "c6in.xlarge"], u32::MAX, u32::MAX)).await;
        assert!(matches!(result, Err(CloudError::Guardrail(_))));
    }

    #[tokio::test]
    async fn capacity_shortfall_skips_type() -> Result<(), CloudError> {
        let mock = MockEc2 { capacity_out: Some("c6in.xlarge".to_string()), ..Default::default() };
        let fleet = FleetManager::new(&mock);
        let ids = fleet.launch_wave(&spec(&["c7i.xlarge", "c6in.xlarge"], 2, 10)).await?;
        assert_eq!(ids.len(), 2);
        Ok(())
    }

    #[tokio::test]
    async fn keep_only_terminates_losers() -> Result<(), CloudError> {
        let mock = MockEc2::default();
        let fleet = FleetManager::new(&mock);
        let ids = fleet.launch_wave(&spec(&["c7i.xlarge"], 3, 10)).await?;
        let winner = ids.first().cloned().unwrap_or_default();
        let killed = fleet.keep_only("w1", std::slice::from_ref(&winner)).await?;
        assert_eq!(killed, 2);
        let alive: Vec<InstanceInfo> = fleet
            .wave_status("w1")
            .await?
            .into_iter()
            .filter(|i| i.state == InstanceState::Running)
            .collect();
        assert_eq!(alive.len(), 1);
        assert_eq!(alive.first().map(|i| i.instance_id.clone()), Some(winner));
        Ok(())
    }

    #[tokio::test]
    async fn expand_group_launches_into_winner_pg() -> Result<(), CloudError> {
        let mock = MockEc2::default();
        let fleet = FleetManager::new(&mock);
        let spec = spec(&["c7i.xlarge"], 3, 10);
        let ids = fleet.launch_wave(&spec).await?;
        let winner = ids.first().cloned().unwrap_or_default();
        fleet.keep_only("w1", &[winner]).await?;
        let pg = placement_group_name("w1", "c7i.xlarge");
        let new_ids = fleet.expand_group(&spec, "c7i.xlarge", &pg, 4).await?;
        assert_eq!(new_ids.len(), 4);
        let in_pg = fleet
            .wave_status("w1")
            .await?
            .into_iter()
            .filter(|i| {
                i.state == InstanceState::Running &&
                    i.placement_group.as_deref() == Some(pg.as_str())
            })
            .count();
        assert_eq!(in_pg, 5);
        Ok(())
    }

    #[tokio::test]
    async fn expand_group_guardrail_counts_alive_instances() -> Result<(), CloudError> {
        let mock = MockEc2::default();
        let fleet = FleetManager::new(&mock);
        let spec = spec(&["c7i.xlarge"], 3, 5);
        fleet.launch_wave(&spec).await?;
        let pg = placement_group_name("w1", "c7i.xlarge");
        let result = fleet.expand_group(&spec, "c7i.xlarge", &pg, 3).await;
        assert!(matches!(result, Err(CloudError::Guardrail(_))));
        Ok(())
    }

    #[tokio::test]
    async fn expand_group_tolerates_capacity_shortfall() -> Result<(), CloudError> {
        let mock = MockEc2 { capacity_out: Some("c7i.xlarge".to_string()), ..Default::default() };
        let fleet = FleetManager::new(&mock);
        let spec = spec(&["c7i.xlarge"], 3, 10);
        let pg = placement_group_name("w1", "c7i.xlarge");
        let ids = fleet.expand_group(&spec, "c7i.xlarge", &pg, 2).await?;
        assert!(ids.is_empty());
        Ok(())
    }

    #[test]
    fn user_data_embeds_placeholders() {
        let spec = UserDataSpec {
            agent_url: "http://a/agent",
            collector_addr: "1.2.3.4:9900",
            wave: "w9",
            targets_toml: "[[targets]]\nname = \"t\"",
            agent_sha256: "deadbeef",
            collector_token: "tok-1",
        };
        let b64 = render_user_data(&spec);
        let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(b64) else {
            unreachable!("base64 we just encoded must decode");
        };
        let text = String::from_utf8_lossy(&decoded);
        assert!(text.contains("http://a/agent"));
        assert!(text.contains("1.2.3.4:9900"));
        assert!(text.contains("--wave w9"));
        assert!(text.contains("tune_os"));
        assert!(text.contains("[[targets]]\nname = \"t\""));
        assert!(text.contains("deadbeef  /opt/hunter-agent"));
        assert!(text.contains("Environment=HUNTER_COLLECTOR_TOKEN=tok-1"));
    }
}
