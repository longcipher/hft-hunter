# Outputs consumed by config/hunter.toml ([fleet] section).

output "subnet_id" {
  description = "Subnet id for [fleet].subnet_id."
  value       = aws_subnet.probe.id
}

output "security_group_id" {
  description = "Security group id for [fleet].security_group_id."
  value       = aws_security_group.probe.id
}

output "instance_profile_name" {
  description = "IAM instance profile for probe instances."
  value       = aws_iam_instance_profile.probe.name
}

output "vpc_id" {
  description = "Hunting VPC id."
  value       = aws_vpc.hunter.id
}
