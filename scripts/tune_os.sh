#!/usr/bin/env bash
# tune_os.sh - kernel & NIC tuning for hft-hunter probe instances.
#
# Idempotent subset of the trading-latency-benchmark tune_os playbook,
# targeted at Amazon Linux 2023 probe machines. Run as root (UserData).
# Items that require a reboot (GRUB C-state changes) are gated behind
# TUNE_CSTATES=1 and are optional for short-lived probe instances.

set -euo pipefail

log() { echo "[tune_os] $*"; }

# --- CPU ---------------------------------------------------------------
tune_cpu() {
  # Performance governor on all cores (no-op on instances without cpufreq).
  for gov in /sys/devices/system/cpu/cpu*/cpufreq/scaling_governor; do
    [ -w "$gov" ] && echo performance > "$gov" || true
  done
  log "cpu governor set to performance (where supported)"

  # Stop irqbalance so IRQ affinity stays where we pin it.
  if systemctl is-active --quiet irqbalance 2>/dev/null; then
    systemctl stop irqbalance
    systemctl disable irqbalance
    log "irqbalance stopped and disabled"
  fi

  # Optional: disable C-states via GRUB (requires reboot).
  if [ "${TUNE_CSTATES:-0}" = "1" ] && [ -f /etc/default/grub ]; then
    if ! grep -q 'processor.max_cstate=0' /etc/default/grub; then
      sed -i 's/^GRUB_CMDLINE_LINUX="/GRUB_CMDLINE_LINUX="processor.max_cstate=0 intel_idle.max_cstate=0 idle=poll /' /etc/default/grub
      grub2-mkconfig -o /boot/grub2/grub.cfg || true
      log "C-states disabled in GRUB; reboot required to take effect"
    fi
  fi
}

# --- Network sysctls ---------------------------------------------------
tune_sysctl() {
  cat > /etc/sysctl.d/99-hft-hunter.conf <<'EOF'
# Busy polling: burn CPU to shave scheduler wakeup latency.
net.core.busy_poll = 50
net.core.busy_read = 50
# Keep the congestion window hot between bursts.
net.ipv4.tcp_slow_start_after_idle = 0
# Drop TCP timestamps: 12 bytes per segment and a little CPU.
net.ipv4.tcp_timestamps = 0
# TCP Fast Open for client and server.
net.ipv4.tcp_fastopen = 3
# 16 MiB socket buffers for burst absorption.
net.core.rmem_max = 16777216
net.core.wmem_max = 16777216
net.ipv4.tcp_rmem = 4096 87380 16777216
net.ipv4.tcp_wmem = 4096 65536 16777216
# Deeper device backlog for bursty ingress.
net.core.netdev_max_backlog = 250000
# Low-latency TCP: disable delayed ACK bunching via quickack-friendly path.
net.ipv4.tcp_low_latency = 1
EOF
  sysctl --system > /dev/null
  log "sysctls applied"
}

# --- NIC (ethtool / ENA) ------------------------------------------------
tune_nic() {
  local iface
  iface="$(ip -o -4 route show to default | awk '{print $5}' | head -n1)"
  [ -n "$iface" ] || { log "no default interface found; skipping NIC tuning"; return; }

  # Kill offloads that add batching latency.
  ethtool -K "$iface" gro off gso off tso off 2>/dev/null || true
  # Disable interrupt coalescing: deliver every packet immediately.
  ethtool -C "$iface" adaptive-rx off rx-usecs 0 tx-usecs 0 2>/dev/null || true
  # Deep rings to survive bursts without drops.
  ethtool -G "$iface" rx 4096 tx 4096 2>/dev/null || true
  log "NIC $iface tuned (offloads/coalescing/rings)"
}

# --- Clock -------------------------------------------------------------
tune_clock() {
  # Amazon Time Sync service for stable, low-jitter time.
  if [ -f /etc/chrony.conf ] && ! grep -q '169.254.169.123' /etc/chrony.conf; then
    sed -i '1i server 169.254.169.123 prefer iburst minpoll 4 maxpoll 4' /etc/chrony.conf
    systemctl restart chronyd || true
    log "chrony pointed at Amazon Time Sync"
  fi
}

tune_cpu
tune_sysctl
tune_nic
tune_clock
log "done"
