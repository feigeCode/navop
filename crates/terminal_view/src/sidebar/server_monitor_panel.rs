//! 终端侧边栏服务器监控面板

use anyhow::{Context as _, Result, anyhow};
use async_trait::async_trait;
use chrono::Utc;
use gpui::prelude::FluentBuilder;
use gpui::{
    AnyElement, App, AppContext, Context, Entity, EventEmitter, FocusHandle, Focusable, Hsla,
    InteractiveElement, IntoElement, ListSizingBehavior, ParentElement, Render, SharedString,
    StatefulInteractiveElement, Styled, Subscription, Task, UniformListScrollHandle, Window, div,
    linear_color_stop, linear_gradient, px, uniform_list,
};
use gpui_component::{
    ActiveTheme, Disableable, Selectable, Sizable, Size, StyledExt,
    button::{Button, ButtonCustomVariant, ButtonVariants as _},
    chart::{AreaChart, LineChart, PieChart},
    h_flex,
    input::{InputEvent, InputState, NumberInputEvent, StepAction},
    progress::Progress,
    spinner::Spinner,
    switch::Switch,
    tooltip::Tooltip,
    v_flex,
};
use one_assets::IconName;
use one_core::gpui_tokio::Tokio;
use one_core::storage::get_config_dir;
use one_ui::{IconButton, IconButtonRole};
use otp::OtpSecret;
use rust_i18n::t;
use serde::{Deserialize, Serialize};
use ssh::{
    ChannelEvent, KeyboardInteractiveRequest, KeyboardInteractiveResponder,
    KeyboardInteractiveTarget, RusshChannel, SshAuth, SshChannel, SshSessionManager,
};
use std::collections::BTreeMap;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use crate::sidebar::terminal_input::{TerminalInput, TerminalNumberInput};
use crate::theme::TerminalColors;

const REFRESH_INTERVAL_SECS: u64 = 3;
const HISTORY_LIMIT: usize = 30;
const MAX_HISTORY_X_AXIS_LABELS: usize = 6;
const DEFAULT_PROCESS_DISPLAY_LIMIT: usize = 100;
const MIN_PROCESS_DISPLAY_LIMIT: usize = 1;
const MAX_PROCESS_DISPLAY_LIMIT: usize = 1000;
const PROCESS_DISPLAY_LIMIT_STEP: usize = 10;
const SERVER_MONITOR_PREFS_FILE: &str = "server-monitor.json";
/// 旧版本曾把监控脚本写入该远端目录；启动监控时按 best-effort 清理，采集本身不再写入主机。
const LEGACY_REMOTE_HELPER_DIR: &str = "$HOME/.onetcli-monitor";

const REMOTE_MONITOR_SCRIPT: &str = r#"#!/usr/bin/env bash
set -u

session_id=""
while [ $# -gt 0 ]; do
  case "$1" in
    --session)
      session_id="$2"
      shift 2
      ;;
    *)
      shift
      ;;
  esac
done

escape_yaml() {
  printf '%s' "$1" | sed 's/\\/\\\\/g; s/"/\\"/g'
}

emit_text() {
  printf '  %s: "%s"\n' "$1" "$(escape_yaml "$2")"
}

emit_number() {
  printf '  %s: %s\n' "$1" "$2"
}

run_with_timeout() {
  if command -v timeout >/dev/null 2>&1; then
    timeout 2 "$@"
  else
    "$@"
  fi
}

supported=true
reason=""
if [ "$(uname -s 2>/dev/null)" != "Linux" ] || [ ! -r /proc/stat ]; then
  supported=false
  reason="Current host is not Linux or /proc is unavailable"
fi

echo "meta:"
emit_text "sessionId" "${session_id:-unknown}"
emit_text "supported" "$supported"
emit_text "reason" "$reason"

echo "os:"
if [ -r /etc/os-release ]; then
  . /etc/os-release
  [ -n "${NAME:-}" ] && emit_text "type" "$NAME"
  [ -n "${ID:-}" ] && emit_text "id" "$ID"
  [ -n "${VERSION:-}" ] && emit_text "version" "$VERSION"
  [ -n "${PRETTY_NAME:-}" ] && emit_text "prettyName" "$PRETTY_NAME"
  [ -n "${VERSION_CODENAME:-}" ] && emit_text "versionCodename" "$VERSION_CODENAME"
else
  emit_text "type" "$(uname -s 2>/dev/null || printf unknown)"
  emit_text "prettyName" "$(uname -sr 2>/dev/null || printf unknown)"
fi

echo "time:"
emit_number "timestamp" "$(date +%s)"
if [ -r /proc/uptime ]; then
  emit_number "uptimeSeconds" "$(cut -d' ' -f1 /proc/uptime)"
fi
emit_text "timezone" "GMT$(date +%z)"
emit_text "timezoneName" "$(date +%Z)"

echo "cpu:"
if [ -r /proc/cpuinfo ]; then
  emit_number "cores" "$(grep -c '^processor' /proc/cpuinfo 2>/dev/null || printf 0)"
fi
echo "  snapshot:"
if [ -r /proc/stat ]; then
  awk '
    /^cpu[0-9]* / || /^cpu / {
      total = $2 + $3 + $4 + $5 + $6 + $7 + $8 + $9 + $10 + $11
      printf "    - name: \"%s\"\n", $1
      printf "      loadUser: %s\n", $2
      printf "      loadSystem: %s\n", $4
      printf "      loadIdle: %s\n", $5
      printf "      loadTotal: %s\n", total
    }
  ' /proc/stat
fi

echo "memory:"
if [ -r /proc/meminfo ]; then
  total="$(awk '/^MemTotal:/ {print $2}' /proc/meminfo)"
  free="$(awk '/^MemFree:/ {print $2}' /proc/meminfo)"
  buffers="$(awk '/^Buffers:/ {print $2}' /proc/meminfo)"
  cached="$(awk '/^Cached:/ {print $2}' /proc/meminfo)"
  swap_total="$(awk '/^SwapTotal:/ {print $2}' /proc/meminfo)"
  swap_free="$(awk '/^SwapFree:/ {print $2}' /proc/meminfo)"
  buffcache=$((buffers + cached))
  used=$((total - free - buffcache))
  swap_used=$((swap_total - swap_free))
  emit_number "total" "$total"
  emit_number "free" "$free"
  emit_number "used" "$used"
  emit_number "buffcache" "$buffcache"
  emit_number "swapTotal" "$swap_total"
  emit_number "swapUsed" "$swap_used"
  emit_number "swapFree" "$swap_free"
fi

echo "fsSize:"
if df -kP -x tmpfs -x devtmpfs -x overlay >/dev/null 2>&1; then
  df -kP -x tmpfs -x devtmpfs -x overlay | tail -n +2 | while read -r fs blocks used available percent mount; do
    printf '  - fs: "%s"\n' "$(escape_yaml "$fs")"
    printf '    size: %s\n' "$blocks"
    printf '    available: %s\n' "$available"
    printf '    percent: "%s"\n' "$percent"
    printf '    mount: "%s"\n' "$(escape_yaml "$mount")"
  done
fi

echo "network:"
if [ -r /proc/uptime ]; then
  emit_number "uptime" "$(cut -d' ' -f1 /proc/uptime)"
fi
echo "  interfaces:"
if [ -d /sys/class/net ]; then
  for nic in /sys/class/net/*; do
    name="$(basename "$nic")"
    case "$name" in
      lo|docker0|veth*|br-*) continue ;;
    esac
    [ -r "$nic/statistics/rx_bytes" ] || continue
    rx="$(cat "$nic/statistics/rx_bytes")"
    tx="$(cat "$nic/statistics/tx_bytes")"
    printf '    - name: "%s"\n' "$(escape_yaml "$name")"
    printf '      rxBytesTotal: %s\n' "$rx"
    printf '      txBytesTotal: %s\n' "$tx"
  done
fi

echo "process:"
emit_number "all" "$(ps -eo pid= | wc -l | awk '{print $1}')"
emit_number "running" "$(ps -eo stat= | awk '$1 ~ /^R/ {c++} END {print c+0}')"
emit_number "blocked" "$(ps -eo stat= | awk '$1 ~ /^D/ {c++} END {print c+0}')"
emit_number "sleeping" "$(ps -eo stat= | awk '$1 ~ /^S/ {c++} END {print c+0}')"
echo "  topsCostCpu:"
ps -eo pid=,pcpu=,rss=,args= --sort=-pcpu | awk '
  {
    pid=$1; cpu=$2; mem=$3; $1=""; $2=""; $3=""
    sub(/^ +/, "", $0)
    gsub(/\\/,"\\\\",$0); gsub(/"/,"\\\"",$0)
    printf "    - pid: %s\n      cpu: %s\n      memory: %s\n      command: \"%s\"\n", pid, cpu, mem, $0
  }
'
echo "  topsCostMemory:"
ps -eo pid=,pcpu=,rss=,args= --sort=-rss | awk '
  {
    pid=$1; cpu=$2; mem=$3; $1=""; $2=""; $3=""
    sub(/^ +/, "", $0)
    gsub(/\\/,"\\\\",$0); gsub(/"/,"\\\"",$0)
    printf "    - pid: %s\n      cpu: %s\n      memory: %s\n      command: \"%s\"\n", pid, cpu, mem, $0
  }
'

echo "accelerators:"
if command -v nvidia-smi >/dev/null 2>&1; then
  nvidia_output="$(run_with_timeout nvidia-smi --query-gpu=index,name,utilization.gpu,memory.used,memory.total,temperature.gpu,power.draw --format=csv,noheader,nounits 2>/dev/null)" || nvidia_output=""
  if [ -n "$nvidia_output" ]; then
    printf '%s\n' "$nvidia_output" | awk -F',' '
      function trim(value) {
        gsub(/^[ \t]+|[ \t]+$/, "", value)
        return value
      }
      function is_number(value) {
        return value ~ /^-?[0-9]+([.][0-9]+)?$/
      }
      {
        device_index = trim($1)
        name = trim($2)
        utilization = trim($3)
        memory_used = trim($4)
        memory_total = trim($5)
        temperature = trim($6)
        power = trim($7)
        if (device_index !~ /^[0-9]+$/ || name == "") next
        gsub(/\\/, "\\\\", name)
        gsub(/"/, "\\\"", name)
        printf "  - vendor: \"nvidia\"\n"
        printf "    index: %s\n", device_index
        printf "    name: \"%s\"\n", name
        if (is_number(utilization)) printf "    utilizationPercent: %s\n", utilization
        if (is_number(memory_used)) printf "    memoryUsedMiB: %s\n", memory_used
        if (is_number(memory_total)) printf "    memoryTotalMiB: %s\n", memory_total
        if (is_number(temperature)) printf "    temperatureC: %s\n", temperature
        if (is_number(power)) printf "    powerWatts: %s\n", power
      }
    '
  fi
fi

if command -v npu-smi >/dev/null 2>&1; then
  npu_output="$(run_with_timeout npu-smi info 2>/dev/null)" || npu_output=""
  if [ -n "$npu_output" ]; then
    printf '%s\n' "$npu_output" | awk '
      function trim(value) {
        gsub(/^[ \t]+|[ \t]+$/, "", value)
        return value
      }
      function first_number(value) {
        if (match(value, /-?[0-9]+([.][0-9]+)?/)) return substr(value, RSTART, RLENGTH)
        return ""
      }
      function last_number(value,    count, parts, idx, result) {
        count = split(value, parts, /[ \t]+/)
        result = ""
        for (idx = 1; idx <= count; idx++) {
          if (parts[idx] ~ /^-?[0-9]+([.][0-9]+)?$/) result = parts[idx]
        }
        return result
      }
      function emit_device() {
        if (pending_index == "" || pending_name == "") return
        gsub(/\\/, "\\\\", pending_name)
        gsub(/"/, "\\\"", pending_name)
        printf "  - vendor: \"ascend\"\n"
        printf "    index: %s\n", pending_index
        printf "    name: \"%s\"\n", pending_name
        if (utilization != "") printf "    utilizationPercent: %s\n", utilization
        if (memory_used != "") printf "    memoryUsedMiB: %s\n", memory_used
        if (memory_total != "") printf "    memoryTotalMiB: %s\n", memory_total
        if (pending_temperature != "") printf "    temperatureC: %s\n", pending_temperature
        if (pending_power != "") printf "    powerWatts: %s\n", pending_power
      }
      BEGIN {
        pending_index = ""
        pending_name = ""
        pending_power = ""
        pending_temperature = ""
        utilization = ""
        memory_used = ""
        memory_total = ""
      }
      /^\|/ {
        line = $0
        sub(/^\|/, "", line)
        sub(/\|[ \t]*$/, "", line)
        cell_count = split(line, cells, "|")
        if (cell_count != 3) next
        for (cell_index = 1; cell_index <= 3; cell_index++) cells[cell_index] = trim(cells[cell_index])

        if (pending_index != "" && cells[2] ~ /^[0-9A-Fa-f]{4}:[0-9A-Fa-f]{2}:[0-9A-Fa-f]{2}[.][0-9]+$/) {
          metrics = cells[3]
          utilization = first_number(metrics)
          slash_count = split(metrics, slash_parts, "/")
          if (slash_count >= 2) {
            memory_used = last_number(slash_parts[slash_count - 1])
            memory_total = first_number(slash_parts[slash_count])
          }
          emit_device()
          pending_index = ""
          pending_name = ""
          pending_power = ""
          pending_temperature = ""
          utilization = ""
          memory_used = ""
          memory_total = ""
          next
        }

        if (cells[1] ~ /^[0-9]+[ \t]+[^ \t]/) {
          split(cells[1], device_parts, /[ \t]+/)
          pending_index = device_parts[1]
          pending_name = substr(cells[1], length(device_parts[1]) + 1)
          pending_name = trim(pending_name)
          pending_power = first_number(cells[3])
          pending_temperature = ""
          if (match(cells[3], /-?[0-9]+([.][0-9]+)?[ \t]+(-?[0-9]+([.][0-9]+)?)/)) {
            temperature_match = substr(cells[3], RSTART, RLENGTH)
            split(temperature_match, temperature_parts, /[ \t]+/)
            pending_temperature = temperature_parts[2]
          }
          if (pending_name !~ /^Ascend /) pending_name = "Ascend " pending_name
        }
      }
    '
  fi
fi
"#;

#[derive(Clone, Debug)]
pub enum ServerMonitorPanelEvent {
    Close,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HistoryLimit(usize);

impl HistoryLimit {
    pub fn new(limit: usize) -> Self {
        Self(limit.max(1))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CpuSnapshot {
    pub name: String,
    pub load_user: u64,
    pub load_system: u64,
    pub load_idle: u64,
    pub load_total: u64,
}

impl CpuSnapshot {
    #[cfg(test)]
    pub fn new(
        name: &str,
        load_user: u64,
        load_system: u64,
        load_idle: u64,
        load_total: u64,
    ) -> Self {
        Self {
            name: name.to_string(),
            load_user,
            load_system,
            load_idle,
            load_total,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CpuUsageCore {
    pub name: String,
    pub percent: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CpuUsageSample {
    pub total_percent: f64,
    pub cores: Vec<CpuUsageCore>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MemoryStats {
    pub total: u64,
    pub free: u64,
    pub used: u64,
    pub buffcache: u64,
    pub swap_total: u64,
    pub swap_used: u64,
    pub swap_free: u64,
}

impl MemoryStats {
    #[cfg(test)]
    pub fn new(
        total: u64,
        free: u64,
        used: u64,
        buffcache: u64,
        swap_total: u64,
        swap_used: u64,
        swap_free: u64,
    ) -> Self {
        Self {
            total,
            free,
            used,
            buffcache,
            swap_total,
            swap_used,
            swap_free,
        }
    }

    pub fn used_percent(&self) -> f64 {
        if self.total == 0 {
            0.0
        } else {
            self.used as f64 * 100.0 / self.total as f64
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AcceleratorVendor {
    Nvidia,
    Ascend,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AcceleratorStats {
    pub vendor: AcceleratorVendor,
    pub index: u32,
    pub name: String,
    pub utilization_percent: Option<f64>,
    pub memory_used_mib: Option<u64>,
    pub memory_total_mib: Option<u64>,
    pub temperature_c: Option<f64>,
    pub power_watts: Option<f64>,
}

impl AcceleratorStats {
    pub fn memory_percent(&self) -> Option<f64> {
        let total = self.memory_total_mib?;
        let used = self.memory_used_mib?;
        if total == 0 {
            return None;
        }
        Some(used as f64 * 100.0 / total as f64)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProcessEntry {
    pub pid: u32,
    pub cpu: f64,
    pub memory: u64,
    pub command: String,
}

impl ProcessEntry {
    #[cfg(test)]
    pub fn new(pid: u32, cpu: f64, memory: u64, command: &str) -> Self {
        Self {
            pid,
            cpu,
            memory,
            command: command.to_string(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
struct OsStats {
    pretty_name: String,
    kind: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
struct TimeStats {
    timestamp: i64,
    uptime_seconds: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
struct DiskStats {
    fs: String,
    size: u64,
    available: u64,
    percent: f64,
    mount: String,
}

#[derive(Clone, Debug, PartialEq)]
struct ProcessStats {
    all: u64,
    running: u64,
    blocked: u64,
    sleeping: u64,
    top_cpu: Vec<ProcessEntry>,
    top_memory: Vec<ProcessEntry>,
}

fn filtered_process_indices(entries: &[ProcessEntry], query: &str, limit: usize) -> Vec<usize> {
    let query = query.trim();
    entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| process_matches_query(entry, query))
        .map(|(index, _)| index)
        .take(limit)
        .collect()
}

fn process_matches_query(entry: &ProcessEntry, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    let name_matches = entry
        .command
        .as_bytes()
        .windows(query.len())
        .any(|candidate| candidate.eq_ignore_ascii_case(query.as_bytes()));
    name_matches
        || (query.bytes().all(|byte| byte.is_ascii_digit())
            && query.parse::<u32>().is_ok_and(|pid| pid == entry.pid))
}

fn normalized_process_limit(value: &str, current: usize) -> usize {
    let value = value.trim();
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return current;
    }
    value
        .parse::<usize>()
        .map(|limit| limit.clamp(MIN_PROCESS_DISPLAY_LIMIT, MAX_PROCESS_DISPLAY_LIMIT))
        .unwrap_or(current)
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct NetworkTotals {
    interfaces: Vec<NetworkInterfaceTotal>,
    sampled_at_uptime: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
struct NetworkInterfaceTotal {
    name: String,
    rx_total: u64,
    tx_total: u64,
}

impl NetworkTotals {
    #[cfg(test)]
    pub fn new(entries: Vec<(&str, u64, u64)>) -> Self {
        Self {
            interfaces: entries
                .into_iter()
                .map(|(name, rx_total, tx_total)| NetworkInterfaceTotal {
                    name: name.to_string(),
                    rx_total,
                    tx_total,
                })
                .collect(),
            sampled_at_uptime: None,
        }
    }

    #[cfg(test)]
    fn with_uptime(mut self, uptime: f64) -> Self {
        self.sampled_at_uptime = Some(uptime);
        self
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct NetworkRateSample {
    pub rx_delta: u64,
    pub tx_delta: u64,
    pub rx_bytes_per_sec: f64,
    pub tx_bytes_per_sec: f64,
}

#[derive(Clone, Debug, PartialEq)]
struct MonitorMeta {
    supported: bool,
    reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
struct ServerStats {
    meta: MonitorMeta,
    os: Option<OsStats>,
    time: Option<TimeStats>,
    cpu_snapshots: Vec<CpuSnapshot>,
    cpu_usage: Option<CpuUsageSample>,
    memory: Option<MemoryStats>,
    accelerators: Vec<AcceleratorStats>,
    disks: Vec<DiskStats>,
    network_totals: Option<NetworkTotals>,
    network_rate: Option<NetworkRateSample>,
    process: Option<ProcessStats>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MonitorTab {
    Overview,
    Gpu,
    Npu,
}

#[derive(Clone, Copy)]
enum ProcessColumn {
    Cpu,
    Memory,
}

#[derive(Clone)]
struct HistoryPoint {
    label: SharedString,
    value: f64,
    ceiling: f64,
}

#[derive(Clone)]
struct NetworkHistoryPoint {
    label: SharedString,
    rx: f64,
    tx: f64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct ServerMonitorPreferences {
    #[serde(default)]
    enabled_connections: BTreeMap<String, bool>,
}

fn server_monitor_prefs_path() -> Result<PathBuf> {
    let config_dir = get_config_dir()?;
    if !config_dir.exists() {
        std::fs::create_dir_all(&config_dir)?;
    }
    Ok(config_dir.join(SERVER_MONITOR_PREFS_FILE))
}

fn load_server_monitor_preferences() -> ServerMonitorPreferences {
    let Ok(path) = server_monitor_prefs_path() else {
        return ServerMonitorPreferences::default();
    };
    if !path.exists() {
        return ServerMonitorPreferences::default();
    }

    match std::fs::read_to_string(&path) {
        Ok(json) => serde_json::from_str(&json).unwrap_or_default(),
        Err(_) => ServerMonitorPreferences::default(),
    }
}

fn save_server_monitor_preferences(preferences: &ServerMonitorPreferences) -> Result<()> {
    let path = server_monitor_prefs_path()?;
    let json = serde_json::to_string_pretty(preferences)?;
    std::fs::write(&path, json)?;
    Ok(())
}

pub struct ServerMonitorPanel {
    connection_id: Option<i64>,
    session_manager: Arc<SshSessionManager>,
    session_id: String,
    focus_handle: FocusHandle,
    auto_show: bool,
    monitor_enabled: bool,
    preparing: bool,
    in_flight: bool,
    last_error: Option<String>,
    refresh_task: Option<Task<()>>,
    current_stats: Option<ServerStats>,
    active_monitor_tab: MonitorTab,
    previous_cpu: Option<Vec<CpuSnapshot>>,
    previous_network: Option<NetworkTotals>,
    previous_timestamp: Option<i64>,
    cpu_history: Vec<f64>,
    rx_history: Vec<f64>,
    tx_history: Vec<f64>,
    process_search_input_state: Entity<InputState>,
    process_limit_input_state: Entity<InputState>,
    process_query: String,
    process_display_limit: usize,
    filtered_cpu_indices: Vec<usize>,
    filtered_memory_indices: Vec<usize>,
    process_cpu_scroll_handle: UniformListScrollHandle,
    process_memory_scroll_handle: UniformListScrollHandle,
    _subscriptions: Vec<Subscription>,
    colors: TerminalColors,
}

impl ServerMonitorPanel {
    pub fn load_monitor_enabled(connection_id: Option<i64>) -> bool {
        let Some(connection_id) = connection_id else {
            return false;
        };

        load_server_monitor_preferences()
            .enabled_connections
            .get(&connection_id.to_string())
            .copied()
            .unwrap_or(false)
    }

    pub fn new(
        connection_id: Option<i64>,
        session_manager: Arc<SshSessionManager>,
        auto_show: bool,
        colors: TerminalColors,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let process_search_input_state = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t!("ServerMonitor.process_filter_placeholder"))
        });
        let process_limit_input_state = cx.new(|cx| {
            InputState::new(window, cx).default_value(DEFAULT_PROCESS_DISPLAY_LIMIT.to_string())
        });
        let subscriptions = Self::subscribe_process_inputs(
            &process_search_input_state,
            &process_limit_input_state,
            window,
            cx,
        );
        Self {
            connection_id,
            session_manager,
            session_id: format!("session-{}", Utc::now().timestamp_millis()),
            focus_handle: cx.focus_handle(),
            auto_show,
            monitor_enabled: false,
            preparing: false,
            in_flight: false,
            last_error: None,
            refresh_task: None,
            current_stats: None,
            active_monitor_tab: MonitorTab::Overview,
            previous_cpu: None,
            previous_network: None,
            previous_timestamp: None,
            cpu_history: Vec::new(),
            rx_history: Vec::new(),
            tx_history: Vec::new(),
            process_search_input_state,
            process_limit_input_state,
            process_query: String::new(),
            process_display_limit: DEFAULT_PROCESS_DISPLAY_LIMIT,
            filtered_cpu_indices: Vec::new(),
            filtered_memory_indices: Vec::new(),
            process_cpu_scroll_handle: UniformListScrollHandle::new(),
            process_memory_scroll_handle: UniformListScrollHandle::new(),
            _subscriptions: subscriptions,
            colors,
        }
    }

    fn subscribe_process_inputs(
        search: &Entity<InputState>,
        limit: &Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Subscription> {
        let search_entity = search.clone();
        let search_subscription = cx.subscribe_in(
            search,
            window,
            move |this, _state, event: &InputEvent, _window, cx| {
                if matches!(event, InputEvent::Change) {
                    this.process_query = search_entity.read(cx).value().to_string();
                    this.refresh_process_filter();
                    this.reset_process_scroll_positions();
                    cx.notify();
                }
            },
        );
        let limit_entity = limit.clone();
        let limit_change = cx.subscribe_in(
            limit,
            window,
            move |this, _state, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::Change) {
                    let value = limit_entity.read(cx).value().to_string();
                    let parsed = value.trim().parse::<usize>().ok();
                    let next = normalized_process_limit(&value, this.process_display_limit);
                    this.set_process_display_limit(next);
                    if parsed.is_some_and(|parsed| parsed != next) {
                        limit_entity.update(cx, |state, cx| {
                            state.set_value(next.to_string(), window, cx);
                        });
                    }
                    cx.notify();
                }
            },
        );
        let limit_entity = limit.clone();
        let limit_step = cx.subscribe_in(
            limit,
            window,
            move |this, _state, event: &NumberInputEvent, window, cx| {
                let NumberInputEvent::Step(action) = event;
                let next = match action {
                    StepAction::Increment => this
                        .process_display_limit
                        .saturating_add(PROCESS_DISPLAY_LIMIT_STEP),
                    StepAction::Decrement => this
                        .process_display_limit
                        .saturating_sub(PROCESS_DISPLAY_LIMIT_STEP),
                };
                let next = next.clamp(MIN_PROCESS_DISPLAY_LIMIT, MAX_PROCESS_DISPLAY_LIMIT);
                this.set_process_display_limit(next);
                limit_entity.update(cx, |state, cx| {
                    state.set_value(next.to_string(), window, cx);
                });
                cx.notify();
            },
        );
        vec![search_subscription, limit_change, limit_step]
    }

    fn set_process_display_limit(&mut self, limit: usize) {
        if self.process_display_limit == limit {
            return;
        }
        self.process_display_limit = limit;
        self.refresh_process_filter();
        self.reset_process_scroll_positions();
    }

    fn reset_process_scroll_positions(&mut self) {
        self.process_cpu_scroll_handle = UniformListScrollHandle::new();
        self.process_memory_scroll_handle = UniformListScrollHandle::new();
    }

    fn refresh_process_filter(&mut self) {
        let Some(process) = self
            .current_stats
            .as_ref()
            .and_then(|stats| stats.process.as_ref())
        else {
            self.filtered_cpu_indices.clear();
            self.filtered_memory_indices.clear();
            return;
        };
        self.filtered_cpu_indices = filtered_process_indices(
            &process.top_cpu,
            &self.process_query,
            self.process_display_limit,
        );
        self.filtered_memory_indices = filtered_process_indices(
            &process.top_memory,
            &self.process_query,
            self.process_display_limit,
        );
    }

    pub fn set_colors(&mut self, colors: TerminalColors, cx: &mut Context<Self>) {
        self.colors = colors;
        cx.notify();
    }

    pub fn restore_monitoring(&mut self, cx: &mut Context<Self>) {
        if !self.auto_show || self.monitor_enabled || self.preparing {
            return;
        }
        self.monitor_enabled = true;
        self.refresh_now(cx);
        self.ensure_refresh_loop(cx);
    }

    pub fn reconnect(&mut self, cx: &mut Context<Self>) {
        self.in_flight = false;
        if self.monitor_enabled {
            self.refresh_now(cx);
        } else {
            cx.notify();
        }
    }

    fn start_monitoring(&mut self, cx: &mut Context<Self>) {
        if self.preparing {
            return;
        }

        self.auto_show = true;
        self.persist_monitor_enabled(true);
        self.preparing = true;
        self.last_error = None;
        cx.notify();

        let session_manager = self.session_manager.clone();
        let session_id = self.session_id.clone();
        let task = Tokio::spawn(cx, async move {
            cleanup_legacy_remote_monitor(session_manager.clone()).await;
            let payload = collect_remote_stats(session_manager, &session_id).await?;
            let stats = parse_server_stats(&payload)?;
            Ok::<_, anyhow::Error>(stats)
        });

        cx.spawn(async move |this, cx| match task.await {
            Ok(Ok(stats)) => {
                let _ = this.update(cx, |this, cx| {
                    this.preparing = false;
                    this.monitor_enabled = true;
                    this.last_error = None;
                    this.apply_stats(stats);
                    this.ensure_refresh_loop(cx);
                    cx.notify();
                });
            }
            Ok(Err(error)) => {
                let _ = this.update(cx, |this, cx| {
                    this.preparing = false;
                    this.monitor_enabled = false;
                    this.last_error = Some(format!("{error}"));
                    cx.notify();
                });
            }
            Err(error) => {
                let _ = this.update(cx, |this, cx| {
                    this.preparing = false;
                    this.monitor_enabled = false;
                    this.last_error = Some(format!("{error}"));
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub fn stop_monitoring(&mut self, cx: &mut Context<Self>) {
        self.auto_show = false;
        self.monitor_enabled = false;
        self.persist_monitor_enabled(false);
        self.refresh_task = None;
        self.last_error = None;
        self.preparing = false;
        self.in_flight = false;
        self.current_stats = None;
        self.active_monitor_tab = MonitorTab::Overview;
        self.previous_cpu = None;
        self.previous_network = None;
        self.previous_timestamp = None;
        self.cpu_history.clear();
        self.rx_history.clear();
        self.tx_history.clear();
        cx.notify();
    }

    fn ensure_refresh_loop(&mut self, cx: &mut Context<Self>) {
        if self.refresh_task.is_some() {
            cx.notify();
            return;
        }

        self.refresh_task = Some(cx.spawn(async move |this, cx| {
            loop {
                let should_continue = this
                    .update(cx, |this, cx| {
                        if !this.monitor_enabled {
                            this.refresh_task = None;
                            return false;
                        }
                        this.refresh_now(cx);
                        true
                    })
                    .unwrap_or(false);

                if !should_continue {
                    break;
                }

                cx.background_executor()
                    .timer(Duration::from_secs(REFRESH_INTERVAL_SECS))
                    .await;
            }
        }));
    }

    fn refresh_now(&mut self, cx: &mut Context<Self>) {
        if !self.monitor_enabled || self.preparing || self.in_flight {
            return;
        }

        self.in_flight = true;
        let session_manager = self.session_manager.clone();
        let session_id = self.session_id.clone();
        let needs_prepare = self.current_stats.is_none();

        let task = Tokio::spawn(cx, async move {
            refresh_remote_stats(session_manager, &session_id, needs_prepare).await
        });

        cx.spawn(async move |this, cx| match task.await {
            Ok(Ok(stats)) => {
                let _ = this.update(cx, |this, cx| {
                    this.in_flight = false;
                    this.last_error = None;
                    this.apply_stats(stats);
                    cx.notify();
                });
            }
            Ok(Err(error)) => {
                let _ = this.update(cx, |this, cx| {
                    this.in_flight = false;
                    this.last_error = Some(format!("{error}"));
                    cx.notify();
                });
            }
            Err(error) => {
                let _ = this.update(cx, |this, cx| {
                    this.in_flight = false;
                    this.last_error = Some(format!("{error}"));
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn apply_stats(&mut self, mut stats: ServerStats) {
        if let Some(time) = &stats.time {
            if let Some(previous) = &self.previous_cpu {
                stats.cpu_usage = Some(sample_cpu_usage(previous, &stats.cpu_snapshots));
                if let Some(cpu_usage) = &stats.cpu_usage {
                    push_history_point(
                        &mut self.cpu_history,
                        cpu_usage.total_percent,
                        HistoryLimit::new(HISTORY_LIMIT),
                    );
                }
            }

            if let Some(current_network) = &stats.network_totals {
                if let (Some(previous_network), Some(previous_timestamp)) =
                    (&self.previous_network, self.previous_timestamp)
                {
                    let interval_secs = (time.timestamp - previous_timestamp).max(1) as f64;
                    let sampled =
                        sample_network_rates(previous_network, current_network, interval_secs);
                    push_history_point(
                        &mut self.rx_history,
                        sampled.rx_bytes_per_sec,
                        HistoryLimit::new(HISTORY_LIMIT),
                    );
                    push_history_point(
                        &mut self.tx_history,
                        sampled.tx_bytes_per_sec,
                        HistoryLimit::new(HISTORY_LIMIT),
                    );
                    stats.network_rate = Some(sampled);
                }
            }

            self.previous_timestamp = Some(time.timestamp);
        }

        if !stats.cpu_snapshots.is_empty() {
            self.previous_cpu = Some(stats.cpu_snapshots.clone());
        }
        if let Some(network_totals) = &stats.network_totals {
            self.previous_network = Some(network_totals.clone());
        }

        self.current_stats = Some(stats);
        self.refresh_process_filter();
        if !self
            .available_monitor_tabs()
            .contains(&self.active_monitor_tab)
        {
            self.active_monitor_tab = MonitorTab::Overview;
        }
    }

    fn render_status_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let status = self
            .current_stats
            .as_ref()
            .and_then(|stats| stats.os.as_ref().map(|os| os.pretty_name.clone()))
            .filter(|subtitle| !subtitle.trim().is_empty());
        let uptime = self
            .current_stats
            .as_ref()
            .and_then(|stats| stats.time.as_ref())
            .and_then(|time| time.uptime_seconds)
            .map(format_uptime)
            .unwrap_or_default();
        let status = status.map(|subtitle| {
            if uptime.is_empty() {
                subtitle
            } else {
                format!("{subtitle} · {uptime}")
            }
        });

        h_flex()
            .h_9()
            .px_3()
            .items_center()
            .justify_between()
            .border_b_1()
            .border_color(self.colors.border)
            .child(div().flex_1().min_w_0().when_some(status, |this, status| {
                this.text_xs()
                    .text_color(self.colors.muted_foreground)
                    .overflow_hidden()
                    .text_ellipsis()
                    .child(status)
            }))
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .text_color(self.colors.muted_foreground)
                            .child(t!("ServerMonitor.monitoring")),
                    )
                    .child(
                        Switch::new("server-monitor-toggle")
                            .checked(self.monitor_enabled)
                            .small()
                            .disabled(self.preparing)
                            .on_click(cx.listener(|this, checked: &bool, _window, cx| {
                                if *checked {
                                    this.start_monitoring(cx);
                                } else {
                                    this.stop_monitoring(cx);
                                }
                            })),
                    )
                    .child(
                        IconButton::new("server-monitor-refresh", IconName::Refresh.mono())
                            .role(IconButtonRole::Compact)
                            .disabled(!self.monitor_enabled || self.preparing)
                            .tooltip(t!("ServerMonitor.refresh"))
                            .on_click(cx.listener(|this, _, _window, cx| {
                                this.refresh_now(cx);
                            })),
                    ),
            )
    }

    fn render_start_state(&self, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_3()
            .px_6()
            .child(
                div()
                    .text_center()
                    .text_sm()
                    .text_color(self.colors.muted_foreground)
                    .child(t!("ServerMonitor.start_hint")),
            )
            .when_some(self.last_error.clone(), |this, error| {
                this.child(
                    div()
                        .w_full()
                        .rounded_md()
                        .bg(cx.theme().danger.opacity(0.08))
                        .p_3()
                        .text_xs()
                        .text_color(cx.theme().danger)
                        .child(error),
                )
            })
            .child(
                Button::new("server-monitor-start")
                    .label(t!("ServerMonitor.start"))
                    .on_click(cx.listener(|this, _, _window, cx| {
                        this.start_monitoring(cx);
                    })),
            )
    }

    fn persist_monitor_enabled(&self, enabled: bool) {
        let Some(connection_id) = self.connection_id else {
            return;
        };

        let mut preferences = load_server_monitor_preferences();
        let key = connection_id.to_string();
        let current = preferences
            .enabled_connections
            .get(&key)
            .copied()
            .unwrap_or(false);
        if current == enabled {
            return;
        }

        if enabled {
            preferences.enabled_connections.insert(key, true);
        } else {
            preferences.enabled_connections.remove(&key);
        }

        if let Err(error) = save_server_monitor_preferences(&preferences) {
            tracing::warn!(
                "Failed to persist server monitor preference for connection {}: {}",
                connection_id,
                error
            );
        }
    }

    fn render_preparing(&self) -> impl IntoElement {
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_2()
            .child(Spinner::new().small())
            .child(
                div()
                    .text_sm()
                    .text_color(self.colors.muted_foreground)
                    .child(t!("ServerMonitor.preparing")),
            )
    }

    fn render_banner(&self, cx: &mut Context<Self>) -> AnyElement {
        let unsupported = self
            .current_stats
            .as_ref()
            .and_then(|stats| (!stats.meta.supported).then_some(stats.meta.reason.clone()))
            .flatten();

        let message = unsupported.or_else(|| self.last_error.clone());
        match message {
            Some(message) => div()
                .rounded_md()
                .bg(cx.theme().warning.opacity(0.12))
                .p_3()
                .text_xs()
                .text_color(cx.theme().warning)
                .child(message)
                .into_any_element(),
            None => div().into_any_element(),
        }
    }

    fn available_monitor_tabs(&self) -> Vec<MonitorTab> {
        let has_gpu = self.current_stats.as_ref().is_some_and(|stats| {
            stats
                .accelerators
                .iter()
                .any(|device| device.vendor == AcceleratorVendor::Nvidia)
        });
        let has_npu = self.current_stats.as_ref().is_some_and(|stats| {
            stats
                .accelerators
                .iter()
                .any(|device| device.vendor == AcceleratorVendor::Ascend)
        });

        let mut tabs = vec![MonitorTab::Overview];
        if has_gpu {
            tabs.push(MonitorTab::Gpu);
        }
        if has_npu {
            tabs.push(MonitorTab::Npu);
        }
        tabs
    }

    fn render_monitor_tabs(&self, cx: &mut Context<Self>) -> AnyElement {
        let buttons = self.available_monitor_tabs().into_iter().map(|tab| {
            let (id, label) = match tab {
                MonitorTab::Overview => ("overview", t!("ServerMonitor.overview").to_string()),
                MonitorTab::Gpu => ("gpu", t!("ServerMonitor.gpu").to_string()),
                MonitorTab::Npu => ("npu", t!("ServerMonitor.npu").to_string()),
            };
            let selected = tab == self.active_monitor_tab;
            let style = ButtonCustomVariant::new(cx)
                .color(if selected {
                    self.colors.accent.opacity(0.16)
                } else {
                    self.colors.background.opacity(0.0)
                })
                .foreground(if selected {
                    self.colors.foreground
                } else {
                    self.colors.muted_foreground
                })
                .hover(self.colors.accent.opacity(0.12))
                .active(self.colors.accent.opacity(0.24));
            Button::new(format!("server-monitor-tab-{id}"))
                .label(label)
                .with_size(Size::Small)
                .selected(selected)
                .custom(style)
                .on_click(cx.listener(move |this, _, _window, cx| {
                    this.active_monitor_tab = tab;
                    cx.notify();
                }))
        });

        h_flex()
            .w_full()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(self.colors.border)
            .bg(self.colors.background)
            .child(
                h_flex()
                    .gap_1()
                    .p_1()
                    .rounded_md()
                    .bg(self.colors.muted)
                    .children(buttons),
            )
            .into_any_element()
    }

    fn render_metrics(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let stats = self.current_stats.as_ref();
        let cpu_value = stats
            .and_then(|stats| stats.cpu_usage.as_ref())
            .map(|cpu| format!("{:.1}%", cpu.total_percent))
            .unwrap_or_else(|| t!("ServerMonitor.unavailable").to_string());
        let memory_text = stats
            .and_then(|stats| stats.memory.as_ref())
            .map(|memory| {
                format!(
                    "{} / {} ({:.1}%)",
                    format_kib(memory.used),
                    format_kib(memory.total),
                    memory.used_percent()
                )
            })
            .unwrap_or_else(|| t!("ServerMonitor.unavailable").to_string());
        let network_text = stats
            .and_then(|stats| stats.network_rate.as_ref())
            .map(|rate| {
                format!(
                    "↓{} ↑{}",
                    format_bytes_per_sec(rate.rx_bytes_per_sec),
                    format_bytes_per_sec(rate.tx_bytes_per_sec)
                )
            })
            .unwrap_or_else(|| t!("ServerMonitor.unavailable").to_string());

        v_flex()
            .gap_3()
            .child(self.render_banner(cx))
            .child(self.render_card(
                t!("ServerMonitor.cpu"),
                cpu_value,
                self.render_cpu_chart(cx),
                cx,
            ))
            .child(self.render_card(
                t!("ServerMonitor.memory"),
                memory_text,
                self.render_memory_chart(cx),
                cx,
            ))
            .child(self.render_card(
                t!("ServerMonitor.disk"),
                t!("ServerMonitor.disk_hint").to_string(),
                self.render_disk_list(cx),
                cx,
            ))
            .child(self.render_card(
                t!("ServerMonitor.network"),
                network_text,
                self.render_network_chart(cx),
                cx,
            ))
            .child(self.render_card(
                t!("ServerMonitor.processes"),
                t!("ServerMonitor.process_hint").to_string(),
                self.render_process_lists(cx),
                cx,
            ))
    }

    fn render_active_monitor_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        match self.active_monitor_tab {
            MonitorTab::Overview => self.render_metrics(cx).into_any_element(),
            MonitorTab::Gpu => self.render_accelerator_tab(AcceleratorVendor::Nvidia, cx),
            MonitorTab::Npu => self.render_accelerator_tab(AcceleratorVendor::Ascend, cx),
        }
    }

    fn render_accelerator_tab(
        &self,
        vendor: AcceleratorVendor,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let devices = self
            .current_stats
            .as_ref()
            .map(|stats| {
                stats
                    .accelerators
                    .iter()
                    .filter(|device| device.vendor == vendor)
                    .cloned()
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();

        if devices.is_empty() {
            return placeholder(t!("ServerMonitor.unavailable"), &self.colors);
        }

        v_flex()
            .gap_3()
            .children(
                devices
                    .into_iter()
                    .map(|device| self.render_accelerator_device(device, cx)),
            )
            .into_any_element()
    }

    fn render_accelerator_device(
        &self,
        device: AcceleratorStats,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let vendor_key = match device.vendor {
            AcceleratorVendor::Nvidia => "gpu",
            AcceleratorVendor::Ascend => "npu",
        };
        let device_id = format!("{vendor_key}-{}", device.index);
        let utilization = device
            .utilization_percent
            .map(|value| value.clamp(0.0, 100.0));
        let memory_percent = device.memory_percent().map(|value| value.clamp(0.0, 100.0));
        let environment = accelerator_environment_text(&device);

        v_flex()
            .w_full()
            .gap_3()
            .rounded_lg()
            .border_1()
            .border_color(self.colors.border)
            .bg(self.colors.background)
            .p_3()
            .child(
                h_flex()
                    .justify_between()
                    .items_start()
                    .gap_3()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(
                                div()
                                    .text_sm()
                                    .font_semibold()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .child(device.name.clone()),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(self.colors.muted_foreground)
                                    .child(format!(
                                        "{} · #{}",
                                        match device.vendor {
                                            AcceleratorVendor::Nvidia =>
                                                t!("ServerMonitor.gpu").to_string(),
                                            AcceleratorVendor::Ascend =>
                                                t!("ServerMonitor.npu").to_string(),
                                        },
                                        device.index
                                    )),
                            ),
                    )
                    .when(!environment.is_empty(), |this| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(self.colors.muted_foreground)
                                .child(environment),
                        )
                    }),
            )
            .when_some(utilization, |this, utilization| {
                this.child(render_accelerator_metric(
                    format!("{device_id}-utilization"),
                    t!("ServerMonitor.utilization").to_string(),
                    format!("{utilization:.1}%"),
                    utilization,
                    cx.theme().chart_1,
                ))
            })
            .when(
                device.memory_used_mib.is_some()
                    && device.memory_total_mib.is_some_and(|total| total > 0),
                |this| {
                    this.child(render_accelerator_metric(
                        format!("{device_id}-memory"),
                        t!("ServerMonitor.memory").to_string(),
                        format!(
                            "{} / {}",
                            format_mib(device.memory_used_mib.unwrap_or_default()),
                            format_mib(device.memory_total_mib.unwrap_or_default())
                        ),
                        memory_percent.unwrap_or_default(),
                        cx.theme().chart_2,
                    ))
                },
            )
            .into_any_element()
    }

    fn render_card(
        &self,
        title: impl Into<SharedString>,
        summary: impl Into<SharedString>,
        body: AnyElement,
        _cx: &mut Context<Self>,
    ) -> AnyElement {
        let title: SharedString = title.into();
        let summary: SharedString = summary.into();
        v_flex()
            .w_full()
            .gap_2()
            .rounded_lg()
            .border_1()
            .border_color(self.colors.border)
            .bg(self.colors.background)
            .p_3()
            .child(
                h_flex()
                    .justify_between()
                    .items_start()
                    .child(div().text_sm().font_semibold().child(title))
                    .child(
                        div()
                            .text_xs()
                            .text_color(self.colors.muted_foreground)
                            .child(summary),
                    ),
            )
            .child(body)
            .into_any_element()
    }

    fn render_cpu_chart(&self, _cx: &mut Context<Self>) -> AnyElement {
        let cpu_usage = self
            .current_stats
            .as_ref()
            .and_then(|stats| stats.cpu_usage.as_ref());

        if self.cpu_history.is_empty() {
            return cpu_usage
                .filter(|usage| !usage.cores.is_empty())
                .map(|usage| render_cpu_core_grid(&usage.cores, &self.colors))
                .unwrap_or_else(|| placeholder(t!("ServerMonitor.awaiting_data"), &self.colors));
        }

        cpu_usage
            .filter(|usage| !usage.cores.is_empty())
            .map(|usage| {
                v_flex()
                    .gap_3()
                    .child(render_cpu_history_chart(&self.cpu_history, &self.colors))
                    .child(render_cpu_core_grid(&usage.cores, &self.colors))
                    .into_any_element()
            })
            .unwrap_or_else(|| render_cpu_history_chart(&self.cpu_history, &self.colors))
    }

    fn render_memory_chart(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(memory) = self
            .current_stats
            .as_ref()
            .and_then(|stats| stats.memory.as_ref())
        else {
            return placeholder(t!("ServerMonitor.unavailable"), &self.colors);
        };

        let segments = vec![
            MemorySegment::new("used", memory.used as f64, cx.theme().chart_2),
            MemorySegment::new("cache", memory.buffcache as f64, cx.theme().chart_3),
            MemorySegment::new("free", memory.free as f64, cx.theme().chart_4),
        ];

        h_flex()
            .items_center()
            .justify_between()
            .child(
                div().h(px(112.0)).w(px(112.0)).child(
                    PieChart::new(segments.clone())
                        .value(|segment| segment.value as f32)
                        .color(|segment| segment.color)
                        .inner_radius(30.0)
                        .outer_radius(52.0),
                ),
            )
            .child(
                v_flex()
                    .gap_1()
                    .children(segments.into_iter().map(|segment| {
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(div().size_2().rounded_full().bg(segment.color))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(self.colors.muted_foreground)
                                    .child(format!(
                                        "{} {}",
                                        segment.label,
                                        format_kib(segment.value as u64)
                                    )),
                            )
                    })),
            )
            .into_any_element()
    }

    fn render_disk_list(&self, _cx: &mut Context<Self>) -> AnyElement {
        let disks = self
            .current_stats
            .as_ref()
            .map(|stats| stats.disks.clone())
            .unwrap_or_default();

        if disks.is_empty() {
            return placeholder(t!("ServerMonitor.unavailable"), &self.colors);
        }

        v_flex()
            .gap_2()
            .children(disks.into_iter().map(|disk| {
                let mount = disk.mount.clone();
                v_flex()
                    .gap_1()
                    .child(
                        h_flex()
                            .justify_between()
                            .child(div().text_xs().child(mount.clone()))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(self.colors.muted_foreground)
                                    .child(format!(
                                        "{:.0}% · {}",
                                        disk.percent,
                                        format_kib(disk.available)
                                    )),
                            ),
                    )
                    .child(
                        Progress::new(SharedString::from(format!("disk-{mount}")))
                            .color(self.colors.accent)
                            .value(disk.percent as f32),
                    )
            }))
            .into_any_element()
    }

    fn render_network_chart(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.rx_history.is_empty() || self.tx_history.is_empty() {
            return placeholder(t!("ServerMonitor.awaiting_data"), &self.colors);
        }

        let points = network_history_points(&self.rx_history, &self.tx_history);
        div()
            .h(px(120.0))
            .child(
                LineChart::new(points)
                    .x(|point| point.label.clone())
                    .y(|point| point.rx)
                    .stroke(cx.theme().chart_2)
                    .dot()
                    .y(|point| point.tx)
                    .stroke(cx.theme().chart_4)
                    .tick_margin(history_tick_margin(self.rx_history.len())),
            )
            .into_any_element()
    }

    fn render_process_controls(&self) -> AnyElement {
        h_flex()
            .gap_2()
            .items_center()
            .w_full()
            .child(
                div().flex_1().min_w(px(0.0)).child(
                    TerminalInput::new(&self.process_search_input_state, self.colors.clone())
                        .xsmall()
                        .cleanable(true),
                ),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(self.colors.muted_foreground)
                    .child(t!("ServerMonitor.process_display_limit")),
            )
            .child(
                div().w(px(104.0)).flex_shrink_0().child(
                    TerminalNumberInput::new(&self.process_limit_input_state, self.colors.clone())
                        .xsmall(),
                ),
            )
            .into_any_element()
    }

    fn render_process_lists(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(process) = self
            .current_stats
            .as_ref()
            .and_then(|stats| stats.process.as_ref())
        else {
            return placeholder(t!("ServerMonitor.unavailable"), &self.colors);
        };

        v_flex()
            .gap_2()
            .w_full()
            .child(self.render_process_controls())
            .child(
                h_flex()
                    .gap_4()
                    .items_start()
                    .w_full()
                    .min_w(px(0.0))
                    .on_scroll(|_, _, cx| cx.stop_propagation())
                    .child(self.render_process_column(
                        ProcessColumn::Cpu,
                        t!("ServerMonitor.by_cpu").to_string(),
                        process.top_cpu.len(),
                        cx,
                    ))
                    .child(self.render_process_column(
                        ProcessColumn::Memory,
                        t!("ServerMonitor.by_memory").to_string(),
                        process.top_memory.len(),
                        cx,
                    )),
            )
            .into_any_element()
    }

    fn render_process_column(
        &self,
        column: ProcessColumn,
        title: String,
        total: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (id, indices, scroll_handle) = match column {
            ProcessColumn::Cpu => (
                "server-monitor-process-cpu",
                &self.filtered_cpu_indices,
                &self.process_cpu_scroll_handle,
            ),
            ProcessColumn::Memory => (
                "server-monitor-process-memory",
                &self.filtered_memory_indices,
                &self.process_memory_scroll_handle,
            ),
        };
        let count = indices.len();
        let summary = div()
            .text_xs()
            .text_color(self.colors.muted_foreground)
            .child(format!("{count} / {total}"));
        let rows = if count == 0 {
            div()
                .text_xs()
                .text_color(self.colors.muted_foreground)
                .child(t!("ServerMonitor.process_no_results"))
                .into_any_element()
        } else {
            uniform_list(id, count, {
                cx.processor(move |this, range: Range<usize>, _window, _cx| {
                    let Some(process) = this
                        .current_stats
                        .as_ref()
                        .and_then(|stats| stats.process.as_ref())
                    else {
                        return Vec::new();
                    };
                    let (entries, indices) = match column {
                        ProcessColumn::Cpu => (&process.top_cpu, &this.filtered_cpu_indices),
                        ProcessColumn::Memory => {
                            (&process.top_memory, &this.filtered_memory_indices)
                        }
                    };
                    range
                        .map(|index| {
                            render_process_entry(entries[indices[index]].clone(), &this.colors)
                        })
                        .collect()
                })
            })
            .h(px(320.0))
            .w_full()
            .track_scroll(scroll_handle)
            .with_sizing_behavior(ListSizingBehavior::Auto)
            .into_any_element()
        };
        v_flex()
            .flex_1()
            .min_w(px(0.0))
            .gap_1()
            .child(
                h_flex()
                    .justify_between()
                    .child(div().text_xs().font_semibold().child(title))
                    .child(summary),
            )
            .child(rows)
            .into_any_element()
    }
}

impl EventEmitter<ServerMonitorPanelEvent> for ServerMonitorPanel {}

impl Focusable for ServerMonitorPanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ServerMonitorPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let show_tabs =
            self.monitor_enabled && !self.preparing && self.available_monitor_tabs().len() > 1;
        let tabs = show_tabs.then(|| self.render_monitor_tabs(cx));

        v_flex()
            .size_full()
            .bg(self.colors.background)
            .text_color(self.colors.foreground)
            .child(self.render_status_bar(cx))
            .when_some(tabs, |this, tabs| this.child(tabs))
            .child(
                div()
                    .id("server-monitor-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(
                        v_flex()
                            .flex_shrink_0()
                            .p_3()
                            .gap_3()
                            .child(if self.preparing {
                                self.render_preparing().into_any_element()
                            } else if self.monitor_enabled {
                                self.render_active_monitor_tab(cx)
                            } else {
                                self.render_start_state(cx).into_any_element()
                            }),
                    ),
            )
    }
}

#[derive(Clone)]
struct MemorySegment {
    label: SharedString,
    value: f64,
    color: Hsla,
}

impl MemorySegment {
    fn new(label: &str, value: f64, color: Hsla) -> Self {
        Self {
            label: SharedString::from(label.to_string()),
            value,
            color,
        }
    }
}

fn render_process_entry(entry: ProcessEntry, colors: &TerminalColors) -> AnyElement {
    let foreground = colors.foreground;
    let muted = colors.muted;
    let muted_foreground = colors.muted_foreground;
    let accent = colors.accent;

    let command = entry.command.clone();
    let tooltip_command = command.clone();
    let display_command = command.clone();
    v_flex()
        .id(SharedString::from(format!(
            "process-{}-{}",
            entry.pid, command
        )))
        .w_full()
        .min_w(px(0.0))
        .rounded_md()
        .bg(muted)
        .text_color(foreground)
        .p_2()
        .gap_0p5()
        .cursor_pointer()
        .hover(|style| style.bg(accent.opacity(0.16)))
        .tooltip(move |window, cx| Tooltip::new(tooltip_command.clone()).build(window, cx))
        .child(
            h_flex()
                .justify_between()
                .child(div().text_xs().child(format!("#{}", entry.pid)))
                .child(div().text_xs().text_color(muted_foreground).child(format!(
                    "{:.1}% · {}",
                    entry.cpu,
                    format_kib(entry.memory)
                ))),
        )
        .child(
            div()
                .w_full()
                .min_w(px(0.0))
                .text_xs()
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .child(display_command),
        )
        .into_any_element()
}

fn render_accelerator_metric(
    id: String,
    label: String,
    value: String,
    percent: f64,
    color: Hsla,
) -> AnyElement {
    v_flex()
        .gap_1()
        .child(
            h_flex()
                .justify_between()
                .child(div().text_xs().text_color(color.opacity(0.9)).child(label))
                .child(div().text_xs().font_semibold().child(value)),
        )
        .child(
            Progress::new(SharedString::from(id))
                .color(color)
                .value(percent.clamp(0.0, 100.0) as f32),
        )
        .into_any_element()
}

fn accelerator_environment_text(device: &AcceleratorStats) -> String {
    let mut values = Vec::new();
    if let Some(temperature) = device.temperature_c {
        values.push(format!("{temperature:.0}°C"));
    }
    if let Some(power) = device.power_watts {
        values.push(format!("{power:.0} W"));
    }
    values.join(" · ")
}

fn render_cpu_core_grid(cores: &[CpuUsageCore], colors: &TerminalColors) -> AnyElement {
    v_flex()
        .gap_2()
        .child(
            div()
                .text_xs()
                .text_color(colors.muted_foreground)
                .child(t!("ServerMonitor.per_core").to_string()),
        )
        .child(
            h_flex()
                .w_full()
                .flex_wrap()
                .gap_2()
                .children(cores.iter().map(|core| {
                    let value = core.percent.clamp(0.0, 100.0);
                    let label = core.name.clone();
                    v_flex()
                        .w(px(108.0))
                        .gap_1()
                        .child(
                            h_flex()
                                .justify_between()
                                .child(div().text_xs().child(label.clone()))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(colors.muted_foreground)
                                        .child(format!("{value:.1}%")),
                                ),
                        )
                        .child(
                            Progress::new(SharedString::from(format!("cpu-core-{label}")))
                                .color(colors.accent)
                                .value(value as f32),
                        )
                })),
        )
        .into_any_element()
}

fn render_cpu_history_chart(values: &[f64], colors: &TerminalColors) -> AnyElement {
    let points = history_points(values);
    let stroke = colors.accent;
    div()
        .h(px(120.0))
        .child(
            AreaChart::new(points)
                .x(|point| point.label.clone())
                .y(|point| point.value)
                .stroke(stroke)
                .fill(linear_gradient(
                    0.0,
                    linear_color_stop(stroke.opacity(0.35), 1.0),
                    linear_color_stop(colors.background.opacity(0.1), 0.0),
                ))
                // Keep the Y axis stable at 0..100 so idle CPUs still render a visible chart.
                .y(|point| point.ceiling)
                .stroke(stroke.opacity(0.0))
                .fill(stroke.opacity(0.0))
                .tick_margin(history_tick_margin(values.len())),
        )
        .into_any_element()
}

fn placeholder(message: impl Into<SharedString>, colors: &TerminalColors) -> AnyElement {
    let message: SharedString = message.into();
    div()
        .h(px(72.0))
        .flex()
        .items_center()
        .justify_center()
        .text_xs()
        .text_color(colors.muted_foreground)
        .child(message)
        .into_any_element()
}

fn history_points(values: &[f64]) -> Vec<HistoryPoint> {
    values
        .iter()
        .enumerate()
        .map(|(index, value)| HistoryPoint {
            label: SharedString::from(index.to_string()),
            value: *value,
            ceiling: 100.0,
        })
        .collect()
}

fn network_history_points(rx: &[f64], tx: &[f64]) -> Vec<NetworkHistoryPoint> {
    rx.iter()
        .zip(tx.iter())
        .enumerate()
        .map(|(index, (rx, tx))| NetworkHistoryPoint {
            label: SharedString::from(index.to_string()),
            rx: *rx,
            tx: *tx,
        })
        .collect()
}

fn history_tick_margin(point_count: usize) -> usize {
    if point_count <= MAX_HISTORY_X_AXIS_LABELS {
        1
    } else {
        (point_count + MAX_HISTORY_X_AXIS_LABELS - 1) / MAX_HISTORY_X_AXIS_LABELS
    }
}

pub fn push_history_point(history: &mut Vec<f64>, value: f64, limit: HistoryLimit) {
    history.push(value);
    if history.len() > limit.0 {
        let excess = history.len() - limit.0;
        history.drain(0..excess);
    }
}

pub fn sample_cpu_usage(previous: &[CpuSnapshot], current: &[CpuSnapshot]) -> CpuUsageSample {
    let mut total_percent = 0.0;
    let mut cores = Vec::new();

    for current_snapshot in current {
        let Some(previous_snapshot) = previous
            .iter()
            .find(|snapshot| snapshot.name == current_snapshot.name)
        else {
            continue;
        };

        let delta_total = current_snapshot
            .load_total
            .saturating_sub(previous_snapshot.load_total);
        let delta_idle = current_snapshot
            .load_idle
            .saturating_sub(previous_snapshot.load_idle);
        let percent = if delta_total == 0 {
            0.0
        } else {
            (delta_total.saturating_sub(delta_idle)) as f64 * 100.0 / delta_total as f64
        };

        if current_snapshot.name == "cpu" {
            total_percent = percent;
        } else {
            cores.push(CpuUsageCore {
                name: current_snapshot.name.clone(),
                percent,
            });
        }
    }

    CpuUsageSample {
        total_percent,
        cores,
    }
}

pub fn sample_network_rates(
    previous: &NetworkTotals,
    current: &NetworkTotals,
    interval_secs: f64,
) -> NetworkRateSample {
    let mut rx_delta = 0u64;
    let mut tx_delta = 0u64;

    for current_interface in &current.interfaces {
        if let Some(previous_interface) = previous
            .interfaces
            .iter()
            .find(|candidate| candidate.name == current_interface.name)
        {
            rx_delta += current_interface
                .rx_total
                .saturating_sub(previous_interface.rx_total);
            tx_delta += current_interface
                .tx_total
                .saturating_sub(previous_interface.tx_total);
        }
    }

    let interval_secs = if interval_secs > 0.0 {
        interval_secs
    } else {
        1.0
    };
    NetworkRateSample {
        rx_delta,
        tx_delta,
        rx_bytes_per_sec: rx_delta as f64 / interval_secs,
        tx_bytes_per_sec: tx_delta as f64 / interval_secs,
    }
}

pub fn split_sections(input: &str) -> BTreeMap<String, BTreeMap<String, String>> {
    let mut grouped: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut current_section = None::<String>;

    for raw_line in input.lines() {
        let line = raw_line.trim_end();
        if line.trim().is_empty() {
            continue;
        }

        if !raw_line.starts_with(' ') && line.ends_with(':') && !line.contains(": ") {
            let section = line.trim_end_matches(':').to_string();
            grouped.entry(section.clone()).or_default();
            current_section = Some(section);
            continue;
        }

        if let Some(section) = &current_section {
            grouped
                .entry(section.clone())
                .or_default()
                .push(raw_line.to_string());
        }
    }

    grouped
        .into_iter()
        .map(|(section, body)| (section, flatten_section(&body)))
        .collect()
}

fn flatten_section(lines: &[String]) -> BTreeMap<String, String> {
    #[derive(Clone)]
    struct ParseContext {
        indent: usize,
        path: String,
        next_index: usize,
    }

    let mut output = BTreeMap::new();
    let mut stack: Vec<ParseContext> = Vec::new();
    let mut top_level_index = 0usize;

    for raw_line in lines {
        let indent = raw_line.chars().take_while(|c| *c == ' ').count();
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }

        while stack.last().is_some_and(|context| indent <= context.indent) {
            stack.pop();
        }

        if let Some(item) = trimmed.strip_prefix("- ") {
            let (path, parent_indent) = if let Some(parent) = stack.last_mut() {
                let index = parent.next_index;
                parent.next_index += 1;
                (format!("{}[{index}]", parent.path), parent.indent)
            } else {
                let index = top_level_index;
                top_level_index += 1;
                (format!("[{index}]"), 0)
            };
            if let Some((key, value)) = split_key_value(item) {
                output.insert(format!("{path}.{key}"), clean_scalar(value));
            }
            stack.push(ParseContext {
                indent: indent.max(parent_indent),
                path,
                next_index: 0,
            });
            continue;
        }

        if trimmed.ends_with(':') && !trimmed.contains(": ") {
            let key = trimmed.trim_end_matches(':').trim();
            let path = stack
                .last()
                .map(|parent| format!("{}.{}", parent.path, key))
                .unwrap_or_else(|| key.to_string());
            stack.push(ParseContext {
                indent,
                path,
                next_index: 0,
            });
            continue;
        }

        if let Some((key, value)) = split_key_value(trimmed) {
            let path = stack
                .last()
                .map(|parent| format!("{}.{}", parent.path, key))
                .unwrap_or_else(|| key.to_string());
            output.insert(path, clean_scalar(value));
        }
    }

    output
}

fn split_key_value(line: &str) -> Option<(&str, &str)> {
    let (key, value) = line.split_once(':')?;
    Some((key.trim(), value.trim()))
}

fn clean_scalar(raw: &str) -> String {
    raw.trim_matches('"').to_string()
}

fn parse_server_stats(input: &str) -> Result<ServerStats> {
    let sections = split_sections(input);
    let meta_section = sections.get("meta");
    let supported = meta_section
        .and_then(|section| section.get("supported"))
        .map(|value| value == "true")
        .unwrap_or(true);
    let reason = meta_section
        .and_then(|section| section.get("reason"))
        .cloned()
        .filter(|value| !value.is_empty());

    let os = sections.get("os").and_then(|section| {
        let pretty_name = section.get("prettyName")?.clone();
        Some(OsStats {
            pretty_name,
            kind: section.get("type").cloned(),
        })
    });

    let time = sections.get("time").and_then(|section| {
        Some(TimeStats {
            timestamp: parse_i64(section.get("timestamp")?)?,
            uptime_seconds: section
                .get("uptimeSeconds")
                .and_then(|value| parse_f64(value)),
        })
    });

    let cpu_snapshots = parse_cpu_snapshots(sections.get("cpu"));
    let memory = sections.get("memory").and_then(parse_memory_stats);
    let accelerators = parse_accelerators(sections.get("accelerators"));
    let disks = parse_disk_stats(sections.get("fsSize"));
    let network_totals = sections.get("network").map(parse_network_totals);
    let process = sections.get("process").and_then(parse_process_stats);

    Ok(ServerStats {
        meta: MonitorMeta { supported, reason },
        os,
        time,
        cpu_snapshots,
        cpu_usage: None,
        memory,
        accelerators,
        disks,
        network_totals,
        network_rate: None,
        process,
    })
}

fn parse_cpu_snapshots(section: Option<&BTreeMap<String, String>>) -> Vec<CpuSnapshot> {
    let Some(section) = section else {
        return Vec::new();
    };

    parse_indexed("snapshot", section)
        .into_iter()
        .filter_map(|index| {
            Some(CpuSnapshot {
                name: section.get(&format!("snapshot[{index}].name"))?.clone(),
                load_user: parse_u64(section.get(&format!("snapshot[{index}].loadUser"))?)?,
                load_system: parse_u64(section.get(&format!("snapshot[{index}].loadSystem"))?)?,
                load_idle: parse_u64(section.get(&format!("snapshot[{index}].loadIdle"))?)?,
                load_total: parse_u64(section.get(&format!("snapshot[{index}].loadTotal"))?)?,
            })
        })
        .collect()
}

fn parse_memory_stats(section: &BTreeMap<String, String>) -> Option<MemoryStats> {
    Some(MemoryStats {
        total: parse_u64(section.get("total")?)?,
        free: parse_u64(section.get("free")?)?,
        used: parse_u64(section.get("used")?)?,
        buffcache: parse_u64(section.get("buffcache")?)?,
        swap_total: parse_u64(section.get("swapTotal")?)?,
        swap_used: parse_u64(section.get("swapUsed")?)?,
        swap_free: parse_u64(section.get("swapFree")?)?,
    })
}

fn parse_accelerators(section: Option<&BTreeMap<String, String>>) -> Vec<AcceleratorStats> {
    let Some(section) = section else {
        return Vec::new();
    };

    parse_indexed("", section)
        .into_iter()
        .filter_map(|index| {
            let vendor = match section.get(&format!("[{index}].vendor"))?.as_str() {
                "nvidia" => AcceleratorVendor::Nvidia,
                "ascend" => AcceleratorVendor::Ascend,
                _ => return None,
            };
            let name = section.get(&format!("[{index}].name"))?.trim();
            if name.is_empty() {
                return None;
            }

            Some(AcceleratorStats {
                vendor,
                index: parse_u32(section.get(&format!("[{index}].index"))?)?,
                name: name.to_string(),
                utilization_percent: parse_optional_percent(
                    section.get(&format!("[{index}].utilizationPercent")),
                ),
                memory_used_mib: section
                    .get(&format!("[{index}].memoryUsedMiB"))
                    .and_then(|value| parse_u64(value)),
                memory_total_mib: section
                    .get(&format!("[{index}].memoryTotalMiB"))
                    .and_then(|value| parse_u64(value)),
                temperature_c: section
                    .get(&format!("[{index}].temperatureC"))
                    .and_then(|value| parse_f64(value)),
                power_watts: section
                    .get(&format!("[{index}].powerWatts"))
                    .and_then(|value| parse_f64(value)),
            })
        })
        .collect()
}

fn parse_disk_stats(section: Option<&BTreeMap<String, String>>) -> Vec<DiskStats> {
    let Some(section) = section else {
        return Vec::new();
    };

    parse_indexed("", section)
        .into_iter()
        .filter_map(|index| {
            Some(DiskStats {
                fs: section.get(&format!("[{index}].fs"))?.clone(),
                size: parse_u64(section.get(&format!("[{index}].size"))?)?,
                available: parse_u64(section.get(&format!("[{index}].available"))?)?,
                percent: parse_percent(section.get(&format!("[{index}].percent"))?)?,
                mount: section.get(&format!("[{index}].mount"))?.clone(),
            })
        })
        .collect()
}

fn parse_network_totals(section: &BTreeMap<String, String>) -> NetworkTotals {
    NetworkTotals {
        interfaces: parse_indexed("interfaces", section)
            .into_iter()
            .filter_map(|index| {
                Some(NetworkInterfaceTotal {
                    name: section.get(&format!("interfaces[{index}].name"))?.clone(),
                    rx_total: parse_u64(
                        section.get(&format!("interfaces[{index}].rxBytesTotal"))?,
                    )?,
                    tx_total: parse_u64(
                        section.get(&format!("interfaces[{index}].txBytesTotal"))?,
                    )?,
                })
            })
            .collect(),
        sampled_at_uptime: section.get("uptime").and_then(|value| parse_f64(value)),
    }
}

fn parse_process_stats(section: &BTreeMap<String, String>) -> Option<ProcessStats> {
    Some(ProcessStats {
        all: parse_u64(section.get("all")?)?,
        running: parse_u64(section.get("running")?)?,
        blocked: parse_u64(section.get("blocked")?)?,
        sleeping: parse_u64(section.get("sleeping")?)?,
        top_cpu: parse_process_entries("topsCostCpu", section),
        top_memory: parse_process_entries("topsCostMemory", section),
    })
}

fn parse_process_entries(prefix: &str, section: &BTreeMap<String, String>) -> Vec<ProcessEntry> {
    parse_indexed(prefix, section)
        .into_iter()
        .filter_map(|index| {
            Some(ProcessEntry {
                pid: parse_u32(section.get(&format!("{prefix}[{index}].pid"))?)?,
                cpu: parse_f64(section.get(&format!("{prefix}[{index}].cpu"))?)?,
                memory: parse_u64(section.get(&format!("{prefix}[{index}].memory"))?)?,
                command: section.get(&format!("{prefix}[{index}].command"))?.clone(),
            })
        })
        .collect()
}

fn parse_indexed(prefix: &str, section: &BTreeMap<String, String>) -> Vec<usize> {
    let needle = if prefix.is_empty() {
        "[".to_string()
    } else {
        format!("{prefix}[")
    };

    let mut indices = section
        .keys()
        .filter_map(|key| {
            let rest = key.strip_prefix(&needle)?;
            let (index, _) = rest.split_once(']')?;
            index.parse::<usize>().ok()
        })
        .collect::<Vec<_>>();
    indices.sort_unstable();
    indices.dedup();
    indices
}

fn parse_u64(value: &str) -> Option<u64> {
    value.parse::<u64>().ok().or_else(|| {
        let parsed = value.parse::<f64>().ok()?;
        if !parsed.is_finite() || parsed < 0.0 {
            return None;
        }
        Some(parsed.round() as u64)
    })
}

fn parse_u32(value: &str) -> Option<u32> {
    value.parse::<u32>().ok()
}

fn parse_i64(value: &str) -> Option<i64> {
    value.parse::<i64>().ok()
}

fn parse_f64(value: &str) -> Option<f64> {
    value
        .trim()
        .trim_end_matches('%')
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite())
}

fn parse_percent(value: &str) -> Option<f64> {
    parse_f64(value)
}

fn parse_optional_percent(value: Option<&String>) -> Option<f64> {
    value
        .and_then(|value| parse_percent(value))
        .filter(|value| *value >= 0.0)
}

async fn refresh_remote_stats_inner(
    session_manager: Arc<SshSessionManager>,
    session_id: &str,
    needs_prepare: bool,
) -> Result<ServerStats> {
    if needs_prepare {
        cleanup_legacy_remote_monitor(session_manager.clone()).await;
    }

    let payload = collect_remote_stats(session_manager, session_id).await?;
    let stats = parse_server_stats(&payload)?;
    Ok(stats)
}

async fn refresh_remote_stats(
    session_manager: Arc<SshSessionManager>,
    session_id: &str,
    needs_prepare: bool,
) -> Result<ServerStats> {
    match refresh_remote_stats_inner(session_manager.clone(), session_id, needs_prepare).await {
        Ok(stats) => Ok(stats),
        Err(_error) => {
            session_manager.invalidate().await;
            refresh_remote_stats_inner(session_manager, session_id, true).await
        }
    }
}

/// 旧版本会把监控脚本部署到远端 `~/.onetcli-monitor`；这里按 best-effort 清理，
/// 失败不影响后续采集（采集本身已改为会话推送，不再写入主机）。
async fn cleanup_legacy_remote_monitor(session_manager: Arc<SshSessionManager>) {
    let command = build_legacy_cleanup_command();
    if let Err(error) = exec_capture(&session_manager, &command).await {
        tracing::debug!("legacy monitor helper cleanup failed: {error}");
    }
}

fn build_legacy_cleanup_command() -> String {
    format!("rm -rf {LEGACY_REMOTE_HELPER_DIR}")
}

async fn collect_remote_stats(
    session_manager: Arc<SshSessionManager>,
    session_id: &str,
) -> Result<String> {
    let output = exec_push_script(&session_manager, &build_collect_command(session_id)).await?;
    if output.trim().is_empty() {
        Err(anyhow!("empty monitor payload"))
    } else {
        Ok(output)
    }
}

/// 首页等非终端场景看到的一份远端资源占用快照。
#[derive(Clone, Debug, PartialEq)]
pub struct HostResourceUsage {
    pub os_name: Option<String>,
    pub cpu_cores: Option<usize>,
    pub cpu_percent: Option<f64>,
    pub memory_total_kib: Option<u64>,
    pub memory_percent: Option<f64>,
    pub disk_total_kib: Option<u64>,
    pub disk_percent: Option<f64>,
    pub network_rx_bytes_per_sec: Option<f64>,
    pub network_tx_bytes_per_sec: Option<f64>,
}

impl HostResourceUsage {
    /// 生成卡片上的一行摘要；所有指标都拿不到时返回 None。
    pub fn summary(&self) -> Option<String> {
        let mut parts = Vec::new();
        if let Some(cpu) = self.cpu_percent {
            parts.push(format!("CPU {cpu:.0}%"));
        }
        if let Some(memory) = self.memory_percent {
            parts.push(format!("内存 {memory:.0}%"));
        }
        if let Some(disk) = self.disk_percent {
            parts.push(format!("磁盘 {disk:.0}%"));
        }
        if let (Some(rx), Some(tx)) = (self.network_rx_bytes_per_sec, self.network_tx_bytes_per_sec)
        {
            parts.push(format!(
                "网速 ↑{} ↓{}",
                format_bytes_per_sec(tx),
                format_bytes_per_sec(rx)
            ));
        }
        (!parts.is_empty()).then(|| parts.join(" · "))
    }
}

/// 监控页展示的单个挂载点信息。
#[derive(Clone, Debug, PartialEq)]
pub struct HostDiskUsage {
    pub filesystem: String,
    pub mount: String,
    pub size_kib: u64,
    pub available_kib: u64,
    pub percent: f64,
}

/// 监控页使用的一份完整远端资源快照。
///
/// 与首页的 [`HostResourceUsage`] 不同，这里保留内存构成、逐挂载点磁盘信息、
/// 逻辑核心数和进程数，供独立监控页绘制多指标卡片。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HostMonitorSnapshot {
    pub os_name: Option<String>,
    pub uptime_seconds: Option<f64>,
    pub cpu_percent: Option<f64>,
    pub cpu_cores: Vec<CpuUsageCore>,
    pub memory_total_kib: Option<u64>,
    pub memory_used_kib: Option<u64>,
    pub memory_free_kib: Option<u64>,
    pub memory_cached_kib: Option<u64>,
    pub disks: Vec<HostDiskUsage>,
    pub network_rx_bytes_per_sec: Option<f64>,
    pub network_tx_bytes_per_sec: Option<f64>,
    pub process_count: Option<u64>,
    pub accelerators: Vec<AcceleratorStats>,
}

impl HostMonitorSnapshot {
    pub fn memory_percent(&self) -> Option<f64> {
        let total = self.memory_total_kib?;
        let used = self.memory_used_kib?;
        if total == 0 {
            return None;
        }
        Some(used as f64 * 100.0 / total as f64)
    }

    pub fn cpu_core_count(&self) -> Option<usize> {
        (!self.cpu_cores.is_empty()).then_some(self.cpu_cores.len())
    }
}

/// 独立监控页使用的长连接采集会话。
///
/// 第一次采样会连续读取两次 CPU/网络计数，以便立即得到有意义的占用率；
/// 后续采样复用同一 SSH 会话，并由调用方按页面刷新间隔驱动。
pub struct HostMonitorSession {
    session_manager: Arc<SshSessionManager>,
    session_id: String,
    previous_cpu: Option<Vec<CpuSnapshot>>,
    previous_network: Option<NetworkTotals>,
    prepared: bool,
}

impl HostMonitorSession {
    pub fn new(mut config: crate::SshTerminalConfig, keyboard_interactive: bool) -> Self {
        if keyboard_interactive {
            let responder = HostMonitorMfaResponder {
                target_password: password_from_ssh_auth(&config.ssh_config.auth),
                jump_password: config
                    .ssh_config
                    .jump_server
                    .as_ref()
                    .and_then(|jump| password_from_ssh_auth(&jump.auth)),
                otp: config.otp.clone(),
            };
            config.ssh_config.keyboard_interactive_responder =
                Some(Arc::new(responder) as Arc<dyn KeyboardInteractiveResponder>);
        }
        Self {
            session_manager: Arc::new(SshSessionManager::new(config.ssh_config)),
            session_id: format!("host-monitor-{}", Utc::now().timestamp_millis()),
            previous_cpu: None,
            previous_network: None,
            prepared: false,
        }
    }

    pub async fn sample(&mut self) -> Result<HostMonitorSnapshot> {
        if !self.prepared {
            let first =
                refresh_remote_stats(self.session_manager.clone(), &self.session_id, true).await?;
            self.remember(&first);
            self.prepared = true;
            tokio::time::sleep(Duration::from_millis(250)).await;
        }

        let stats =
            refresh_remote_stats(self.session_manager.clone(), &self.session_id, false).await?;
        let cpu_usage = self
            .previous_cpu
            .as_ref()
            .map(|previous| sample_cpu_usage(previous, &stats.cpu_snapshots));
        let network_rate = match (
            self.previous_network.as_ref(),
            stats.network_totals.as_ref(),
        ) {
            (Some(previous), Some(current)) => network_sampling_interval(previous, current)
                .map(|interval| sample_network_rates(previous, current, interval)),
            _ => None,
        };
        let snapshot =
            build_host_monitor_snapshot(&stats, cpu_usage.as_ref(), network_rate.as_ref());
        self.remember(&stats);
        Ok(snapshot)
    }

    pub async fn disconnect(&self) {
        let _ = self.session_manager.disconnect().await;
    }

    fn remember(&mut self, stats: &ServerStats) {
        if !stats.cpu_snapshots.is_empty() {
            self.previous_cpu = Some(stats.cpu_snapshots.clone());
        }
        if let Some(network) = &stats.network_totals {
            self.previous_network = Some(network.clone());
        }
    }
}

struct HostMonitorMfaResponder {
    target_password: Option<String>,
    jump_password: Option<String>,
    otp: Option<OtpSecret>,
}

impl HostMonitorMfaResponder {
    fn auto_answers(&self, request: &KeyboardInteractiveRequest) -> Option<Vec<String>> {
        let password = match request.target {
            KeyboardInteractiveTarget::JumpServer => self.jump_password.as_deref(),
            KeyboardInteractiveTarget::TargetServer => self.target_password.as_deref(),
        };
        ssh::auto_answer_keyboard_interactive(
            request,
            self.otp.as_ref(),
            password,
            0,
            otp::current_unix_seconds(),
        )
        .or_else(|| request.prompts.is_empty().then(Vec::new))
        .or_else(|| {
            let password = password?;
            (!request.prompts.is_empty()
                && request
                    .prompts
                    .iter()
                    .all(|prompt| ssh::is_password_prompt(&prompt.prompt)))
            .then(|| vec![password.to_string(); request.prompts.len()])
        })
    }
}

#[async_trait]
impl KeyboardInteractiveResponder for HostMonitorMfaResponder {
    async fn respond(&self, request: KeyboardInteractiveRequest) -> Result<Vec<String>> {
        let answers = self.auto_answers(&request);
        tracing::debug!(
            target = ?request.target,
            otp_configured = self.otp.is_some(),
            password_configured = match request.target {
                KeyboardInteractiveTarget::JumpServer => self.jump_password.is_some(),
                KeyboardInteractiveTarget::TargetServer => self.target_password.is_some(),
            },
            prompts = ?request
                .prompts
                .iter()
                .map(|prompt| prompt.prompt.as_str())
                .collect::<Vec<_>>(),
            auto_answered = answers.is_some(),
            "host monitor keyboard-interactive request"
        );
        answers.ok_or_else(|| {
            anyhow!("keyboard-interactive authentication requires unsupported manual input")
        })
    }
}

fn password_from_ssh_auth(auth: &SshAuth) -> Option<String> {
    match auth {
        SshAuth::Password(password) if !password.is_empty() => Some(password.clone()),
        SshAuth::Chain(steps) => steps.iter().find_map(password_from_ssh_auth),
        _ => None,
    }
}

fn build_host_monitor_snapshot(
    stats: &ServerStats,
    cpu_usage: Option<&CpuUsageSample>,
    network_rate: Option<&NetworkRateSample>,
) -> HostMonitorSnapshot {
    HostMonitorSnapshot {
        os_name: stats.os.as_ref().map(|os| os.pretty_name.clone()),
        uptime_seconds: stats.time.as_ref().and_then(|time| time.uptime_seconds),
        cpu_percent: cpu_usage.map(|sample| sample.total_percent),
        cpu_cores: cpu_usage
            .map(|sample| sample.cores.clone())
            .unwrap_or_default(),
        memory_total_kib: stats.memory.as_ref().map(|memory| memory.total),
        memory_used_kib: stats.memory.as_ref().map(|memory| memory.used),
        memory_free_kib: stats.memory.as_ref().map(|memory| memory.free),
        memory_cached_kib: stats.memory.as_ref().map(|memory| memory.buffcache),
        disks: stats
            .disks
            .iter()
            .map(|disk| HostDiskUsage {
                filesystem: disk.fs.clone(),
                mount: disk.mount.clone(),
                size_kib: disk.size,
                available_kib: disk.available,
                percent: disk.percent,
            })
            .collect(),
        network_rx_bytes_per_sec: network_rate.map(|rate| rate.rx_bytes_per_sec),
        network_tx_bytes_per_sec: network_rate.map(|rate| rate.tx_bytes_per_sec),
        process_count: stats.process.as_ref().map(|process| process.all),
        accelerators: stats.accelerators.clone(),
    }
}

#[derive(Default)]
struct ProbeSample {
    uptime: Option<f64>,
    cpu_snapshots: Vec<CpuSnapshot>,
    network_totals: NetworkTotals,
}

/// 用一次性后台 SSH 会话采集远端资源占用（#279）。
///
/// 采集结束后立即断开，不占用终端页签；失败时把错误原样返回，
/// 由调用方决定是重试还是静默降级。
pub async fn probe_host_resource_usage(
    ssh_config: ssh::SshConnectConfig,
) -> Result<HostResourceUsage> {
    let session_manager = Arc::new(SshSessionManager::new(ssh_config));
    let session_id = format!("host-metrics-{}", Utc::now().timestamp_millis());
    let payload = collect_remote_stats(session_manager.clone(), &session_id).await;
    let parsed = payload.and_then(|payload| parse_server_stats(&payload));
    let stats = parsed?;
    tokio::time::sleep(Duration::from_millis(250)).await;
    let next_sample = collect_probe_sample(session_manager.clone())
        .await
        .ok()
        .unwrap_or_default();
    session_manager.disconnect().await.ok();
    let cpu_percent = (stats.cpu_snapshots.iter().any(|item| item.name == "cpu")
        && next_sample
            .cpu_snapshots
            .iter()
            .any(|item| item.name == "cpu"))
    .then(|| sample_cpu_usage(&stats.cpu_snapshots, &next_sample.cpu_snapshots).total_percent);
    let network_rate = stats.network_totals.as_ref().and_then(|previous| {
        network_sampling_interval(previous, &next_sample.network_totals).map(|interval_secs| {
            sample_network_rates(previous, &next_sample.network_totals, interval_secs)
        })
    });
    let disk_total_kib = stats
        .disks
        .iter()
        .find(|disk| disk.mount == "/")
        .map(|disk| disk.size)
        .or_else(|| stats.disks.iter().map(|disk| disk.size).max());
    Ok(HostResourceUsage {
        os_name: stats.os.as_ref().map(|os| os.pretty_name.clone()),
        cpu_cores: stats
            .cpu_usage
            .as_ref()
            .map(|sample| sample.cores.len())
            .filter(|cores| *cores > 0)
            .or_else(|| {
                let cores = stats
                    .cpu_snapshots
                    .iter()
                    .filter(|snapshot| {
                        snapshot.name != "cpu"
                            && snapshot
                                .name
                                .strip_prefix("cpu")
                                .is_some_and(|suffix| !suffix.is_empty())
                    })
                    .count();
                (cores > 0).then_some(cores)
            }),
        cpu_percent,
        memory_total_kib: stats.memory.as_ref().map(|memory| memory.total),
        memory_percent: stats.memory.as_ref().map(|memory| memory.used_percent()),
        disk_total_kib,
        disk_percent: stats.disks.iter().map(|disk| disk.percent).reduce(f64::max),
        network_rx_bytes_per_sec: network_rate.as_ref().map(|sample| sample.rx_bytes_per_sec),
        network_tx_bytes_per_sec: network_rate.as_ref().map(|sample| sample.tx_bytes_per_sec),
    })
}

async fn collect_probe_sample(session_manager: Arc<SshSessionManager>) -> Result<ProbeSample> {
    let output = exec_capture(
        &session_manager,
        r#"
if [ -r /proc/uptime ]; then
  printf 'uptime %s\n' "$(cut -d' ' -f1 /proc/uptime)"
fi
awk '/^cpu[0-9]* / { total = $2 + $3 + $4 + $5 + $6 + $7 + $8 + $9 + $10 + $11; print "cpu", $1, $2, $4, $5, total }' /proc/stat
if [ -d /sys/class/net ]; then
  for nic in /sys/class/net/*; do
    name="$(basename "$nic")"
    case "$name" in
      lo|docker0|veth*|br-*) continue ;;
    esac
    [ -r "$nic/statistics/rx_bytes" ] || continue
    printf 'network %s %s %s\n' "$name" "$(cat "$nic/statistics/rx_bytes")" "$(cat "$nic/statistics/tx_bytes")"
  done
fi
"#,
    )
    .await?;
    Ok(parse_probe_sample_output(&output))
}

fn parse_probe_sample_output(output: &str) -> ProbeSample {
    let mut sample = ProbeSample::default();
    for line in output.lines() {
        let mut fields = line.split_whitespace();
        match fields.next() {
            Some("uptime") => {
                sample.uptime = fields.next().and_then(|value| value.parse().ok());
            }
            Some("cpu") => {
                let Some(name) = fields.next() else {
                    continue;
                };
                let Some(load_user) = fields.next().and_then(|value| value.parse().ok()) else {
                    continue;
                };
                let Some(load_system) = fields.next().and_then(|value| value.parse().ok()) else {
                    continue;
                };
                let Some(load_idle) = fields.next().and_then(|value| value.parse().ok()) else {
                    continue;
                };
                let Some(load_total) = fields.next().and_then(|value| value.parse().ok()) else {
                    continue;
                };
                sample.cpu_snapshots.push(CpuSnapshot {
                    name: name.to_string(),
                    load_user,
                    load_system,
                    load_idle,
                    load_total,
                });
            }
            Some("network") => {
                let Some(name) = fields.next() else {
                    continue;
                };
                let Some(rx_total) = fields.next().and_then(|value| value.parse().ok()) else {
                    continue;
                };
                let Some(tx_total) = fields.next().and_then(|value| value.parse().ok()) else {
                    continue;
                };
                sample
                    .network_totals
                    .interfaces
                    .push(NetworkInterfaceTotal {
                        name: name.to_string(),
                        rx_total,
                        tx_total,
                    });
            }
            _ => {}
        }
    }
    sample.network_totals.sampled_at_uptime = sample.uptime;
    sample
}

#[cfg(test)]
fn parse_cpu_snapshot_output(output: &str) -> Vec<CpuSnapshot> {
    output
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            Some(CpuSnapshot {
                name: fields.next()?.to_string(),
                load_user: fields.next()?.parse().ok()?,
                load_system: fields.next()?.parse().ok()?,
                load_idle: fields.next()?.parse().ok()?,
                load_total: fields.next()?.parse().ok()?,
            })
        })
        .collect()
}

fn network_sampling_interval(previous: &NetworkTotals, current: &NetworkTotals) -> Option<f64> {
    let previous_uptime = previous.sampled_at_uptime?;
    let current_uptime = current.sampled_at_uptime?;
    (current_uptime > previous_uptime).then_some(current_uptime - previous_uptime)
}

/// 执行简单远端命令（不推送脚本），用于 legacy 清理等 best-effort 场景。
async fn exec_capture(session_manager: &Arc<SshSessionManager>, command: &str) -> Result<String> {
    let mut channel = session_manager.open_channel().await?;
    channel.exec(command).await?;
    drain_channel_output(&mut channel).await
}

/// 在当前 SSH 会话内通过 stdin 推送脚本执行，不在远端主机落盘任何文件。
async fn exec_push_script(
    session_manager: &Arc<SshSessionManager>,
    command: &str,
) -> Result<String> {
    let mut channel = session_manager.open_channel().await?;
    channel.exec(command).await?;
    channel.send_data(REMOTE_MONITOR_SCRIPT.as_bytes()).await?;
    channel.eof().await?;
    drain_channel_output(&mut channel).await
}

async fn drain_channel_output(channel: &mut RusshChannel) -> Result<String> {
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut exit_status = 0u32;

    while let Some(event) = channel.recv().await {
        match event {
            ChannelEvent::Data(data) => stdout.extend(data),
            ChannelEvent::ExtendedData { data, .. } => stderr.extend(data),
            ChannelEvent::ExitStatus(status) => exit_status = status,
            ChannelEvent::ExitSignal {
                signal_name,
                error_message,
            } => {
                return Err(anyhow!(
                    "remote command failed with signal {signal_name}: {error_message}"
                ));
            }
            // RFC 4254: EOF only ends the data stream; the exit status
            // arrives after it, so keep reading until the channel closes.
            ChannelEvent::Eof => continue,
            ChannelEvent::Close => break,
        }
    }

    let _ = channel.close().await;
    if exit_status != 0 {
        let stderr = String::from_utf8_lossy(&stderr);
        return Err(anyhow!(
            "remote command exited with status {exit_status}: {stderr}"
        ));
    }

    String::from_utf8(stdout).context("monitor payload is not valid utf-8")
}

/// 通过 `sh -s` 从 stdin 读取监控脚本；`--session` 由脚本自行解析。
fn build_collect_command(session_id: &str) -> String {
    format!("sh -s -- --session {}", shell_quote(session_id))
}

fn shell_quote(value: &str) -> String {
    if value.is_empty() {
        return "''".to_string();
    }

    let mut quoted = String::from("'");
    for ch in value.chars() {
        if ch == '\'' {
            quoted.push_str("'\"'\"'");
        } else {
            quoted.push(ch);
        }
    }
    quoted.push('\'');
    quoted
}

fn format_uptime(seconds: f64) -> String {
    let seconds = seconds as u64;
    let days = seconds / 86_400;
    let hours = (seconds % 86_400) / 3_600;
    let minutes = (seconds % 3_600) / 60;
    if days > 0 {
        format!("{days}d {hours}h")
    } else if hours > 0 {
        format!("{hours}h {minutes}m")
    } else {
        format!("{minutes}m")
    }
}

fn format_kib(value: u64) -> String {
    format_bytes(value * 1024)
}

fn format_mib(value: u64) -> String {
    format_bytes(value.saturating_mul(1024 * 1024))
}

fn format_bytes(value: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let value = value as f64;
    if value >= GB {
        format!("{:.1}G", value / GB)
    } else if value >= MB {
        format!("{:.1}M", value / MB)
    } else if value >= KB {
        format!("{:.1}K", value / KB)
    } else {
        format!("{value:.0}B")
    }
}

fn format_bytes_per_sec(value: f64) -> String {
    format!("{}/s", format_bytes(value as u64))
}

#[cfg(test)]
mod tests {
    use super::{
        AcceleratorVendor, CpuSnapshot, HistoryLimit, HostMonitorMfaResponder, HostResourceUsage,
        MemoryStats, NetworkRateSample, NetworkTotals, ProcessEntry, REMOTE_MONITOR_SCRIPT,
        build_collect_command, build_host_monitor_snapshot, build_legacy_cleanup_command,
        filtered_process_indices, history_points, history_tick_margin, network_sampling_interval,
        normalized_process_limit, parse_cpu_snapshot_output, parse_probe_sample_output,
        parse_server_stats, push_history_point, sample_cpu_usage, sample_network_rates,
        split_sections,
    };

    #[test]
    fn host_resource_usage_summary_skips_missing_metrics() {
        assert_eq!(
            HostResourceUsage {
                os_name: None,
                cpu_cores: None,
                cpu_percent: Some(12.4),
                memory_total_kib: None,
                memory_percent: None,
                disk_total_kib: None,
                disk_percent: Some(51.6),
                network_rx_bytes_per_sec: None,
                network_tx_bytes_per_sec: None,
            }
            .summary()
            .as_deref(),
            Some("CPU 12% · 磁盘 52%")
        );
        assert_eq!(
            HostResourceUsage {
                os_name: None,
                cpu_cores: None,
                cpu_percent: None,
                memory_total_kib: None,
                memory_percent: None,
                disk_total_kib: None,
                disk_percent: None,
                network_rx_bytes_per_sec: None,
                network_tx_bytes_per_sec: None,
            }
            .summary(),
            None
        );
    }

    #[test]
    fn host_resource_usage_summary_includes_network_rates() {
        assert_eq!(
            HostResourceUsage {
                os_name: None,
                cpu_cores: None,
                cpu_percent: None,
                memory_total_kib: None,
                memory_percent: None,
                disk_total_kib: None,
                disk_percent: None,
                network_rx_bytes_per_sec: Some(3_000.0),
                network_tx_bytes_per_sec: Some(1_536.0),
            }
            .summary()
            .as_deref(),
            Some("网速 ↑1.5K/s ↓2.9K/s")
        );
    }

    #[test]
    fn host_monitor_snapshot_projects_rich_stats_for_dashboard() {
        let stats = parse_server_stats(
            r#"
meta:
  supported: true
os:
  type: Linux
  prettyName: Ubuntu 24.04 LTS
time:
  timestamp: 100
  uptimeSeconds: 7200
cpu:
  snapshot:
    - name: "cpu"
      loadUser: 130
      loadSystem: 60
      loadIdle: 910
      loadTotal: 1100
    - name: "cpu0"
      loadUser: 70
      loadSystem: 30
      loadIdle: 450
      loadTotal: 550
memory:
  total: 8192
  free: 1024
  used: 4096
  buffcache: 3072
  swapTotal: 0
  swapUsed: 0
  swapFree: 0
fsSize:
  - fs: "/dev/nvme0n1p2"
    size: 1048576
    available: 524288
    percent: "50%"
    mount: "/"
  - fs: "/dev/nvme0n1p3"
    size: 2097152
    available: 419430
    percent: "80%"
    mount: "/data"
network:
  uptime: 7200
  interfaces:
    - name: "eth0"
      rxBytesTotal: 9000
      txBytesTotal: 7000
process:
  all: 142
  running: 3
  blocked: 1
  sleeping: 138
"#,
        )
        .expect("dashboard payload should parse");
        let cpu = sample_cpu_usage(
            &[
                CpuSnapshot::new("cpu", 100, 40, 860, 1000),
                CpuSnapshot::new("cpu0", 50, 20, 430, 500),
            ],
            &stats.cpu_snapshots,
        );
        let network = NetworkRateSample {
            rx_delta: 2_000,
            tx_delta: 1_000,
            rx_bytes_per_sec: 2_000.0,
            tx_bytes_per_sec: 1_000.0,
        };

        let snapshot = build_host_monitor_snapshot(&stats, Some(&cpu), Some(&network));

        assert_eq!(snapshot.os_name.as_deref(), Some("Ubuntu 24.04 LTS"));
        assert_eq!(snapshot.uptime_seconds, Some(7200.0));
        assert_eq!(snapshot.cpu_percent, Some(50.0));
        assert_eq!(snapshot.cpu_cores.len(), 1);
        assert_eq!(snapshot.memory_total_kib, Some(8192));
        assert_eq!(snapshot.memory_used_kib, Some(4096));
        assert_eq!(snapshot.disks.len(), 2);
        assert_eq!(snapshot.disks[1].mount, "/data");
        assert_eq!(snapshot.disks[1].percent, 80.0);
        assert_eq!(snapshot.network_rx_bytes_per_sec, Some(2_000.0));
        assert_eq!(snapshot.network_tx_bytes_per_sec, Some(1_000.0));
        assert_eq!(snapshot.process_count, Some(142));
    }

    #[test]
    fn monitor_mfa_responder_auto_answers_password_and_totp() {
        let responder = HostMonitorMfaResponder {
            target_password: Some("tester-pass".to_string()),
            jump_password: None,
            otp: Some(
                otp::OtpSecret::from_base32("JBSWY3DPEHPK3PXP")
                    .expect("test OTP secret should parse"),
            ),
        };
        let request = ssh::KeyboardInteractiveRequest {
            target: ssh::KeyboardInteractiveTarget::TargetServer,
            name: "Keyboard-interactive authentication".to_string(),
            instructions: String::new(),
            after_password_accepted: false,
            prompts: vec![
                ssh::KeyboardInteractivePrompt {
                    prompt: "Password:".to_string(),
                    echo: false,
                },
                ssh::KeyboardInteractivePrompt {
                    prompt: "Verification code:".to_string(),
                    echo: false,
                },
            ],
        };

        let answers = responder
            .auto_answers(&request)
            .expect("password + TOTP prompts should be answered automatically");

        assert_eq!(answers[0], "tester-pass");
        assert_eq!(answers[1].len(), 6);
        assert!(answers[1].chars().all(|ch| ch.is_ascii_digit()));

        let password_only = ssh::KeyboardInteractiveRequest {
            target: ssh::KeyboardInteractiveTarget::TargetServer,
            name: "Keyboard-interactive authentication".to_string(),
            instructions: String::new(),
            after_password_accepted: false,
            prompts: vec![ssh::KeyboardInteractivePrompt {
                prompt: "Password: ".to_string(),
                echo: false,
            }],
        };
        assert_eq!(
            responder.auto_answers(&password_only),
            Some(vec!["tester-pass".to_string()])
        );

        let continuation = ssh::KeyboardInteractiveRequest {
            target: ssh::KeyboardInteractiveTarget::TargetServer,
            name: "Keyboard-interactive authentication".to_string(),
            instructions: String::new(),
            after_password_accepted: false,
            prompts: Vec::new(),
        };
        assert_eq!(responder.auto_answers(&continuation), Some(Vec::new()));
    }

    #[test]
    fn host_metrics_cpu_snapshot_parser_reads_total_and_cores() {
        let snapshots = parse_cpu_snapshot_output(
            "cpu 100 40 860 1000\ncpu0 50 20 430 500\ncpu1 50 20 430 500\n",
        );

        assert_eq!(snapshots.len(), 3);
        assert_eq!(snapshots[0].name, "cpu");
        assert_eq!(snapshots[0].load_user, 100);
        assert_eq!(snapshots[0].load_system, 40);
        assert_eq!(snapshots[0].load_idle, 860);
        assert_eq!(snapshots[0].load_total, 1000);
    }

    #[test]
    fn probe_sample_parser_reads_cpu_network_and_remote_uptime() {
        let sample = parse_probe_sample_output(
            "uptime 123.25\ncpu cpu 100 40 860 1000\ncpu cpu0 50 20 430 500\nnetwork eth0 4000 5000\nnetwork ens5 8000 9000\n",
        );

        assert_eq!(sample.uptime, Some(123.25));
        assert_eq!(sample.cpu_snapshots.len(), 2);
        assert_eq!(sample.cpu_snapshots[0].name, "cpu");
        assert_eq!(sample.network_totals.interfaces.len(), 2);
        assert_eq!(sample.network_totals.interfaces[1].name, "ens5");
        assert_eq!(sample.network_totals.interfaces[1].rx_total, 8000);
        assert_eq!(sample.network_totals.interfaces[1].tx_total, 9000);
        assert_eq!(sample.network_totals.sampled_at_uptime, Some(123.25));
    }

    #[test]
    fn network_sampling_interval_uses_remote_uptime_fraction() {
        let previous = NetworkTotals::new(vec![("eth0", 1_000, 2_000)]).with_uptime(10.25);
        let current = NetworkTotals::new(vec![("eth0", 1_150, 2_300)]).with_uptime(10.5);

        assert_eq!(network_sampling_interval(&previous, &current), Some(0.25));
    }

    #[test]
    fn host_probe_samples_rediscover_network_totals_with_uptime() {
        let source = include_str!("server_monitor_panel.rs");

        assert!(REMOTE_MONITOR_SCRIPT.contains(r#"emit_number "uptime""#));
        assert!(source.contains(r#"'network %s %s %s\n'"#));
        assert!(source.contains("network_sampling_interval"));
    }

    #[test]
    fn split_sections_parses_nested_monitor_document() {
        let sections = split_sections(
            r#"
meta:
  supported: true
os:
  prettyName: Ubuntu 24.04 LTS
memory:
  total: 2048
process:
  topsCostCpu:
    - pid: 10
      cpu: 2.5
      memory: 128
      command: sshd
"#,
        );

        assert_eq!(
            sections
                .get("os")
                .and_then(|section| section.get("prettyName")),
            Some(&"Ubuntu 24.04 LTS".to_string())
        );
        assert_eq!(
            sections
                .get("process")
                .and_then(|section| section.get("topsCostCpu[0].command")),
            Some(&"sshd".to_string())
        );
    }

    #[test]
    fn remote_process_collection_does_not_truncate_ps_output() {
        let process_script = REMOTE_MONITOR_SCRIPT
            .split("echo \"process:\"")
            .nth(1)
            .and_then(|script| script.split("echo \"accelerators:\"").next())
            .expect("process section should exist");

        assert_eq!(
            process_script
                .matches("ps -eo pid=,pcpu=,rss=,args= --sort=")
                .count(),
            2
        );
        assert!(
            !process_script.contains("| head"),
            "CPU 和内存排行必须向解析层提供完整 ps 快照"
        );
    }

    #[test]
    fn parse_server_stats_keeps_every_process_entry_and_remote_order() {
        use std::fmt::Write as _;

        let mut payload = String::from(
            "process:\n  all: 24\n  running: 2\n  blocked: 0\n  sleeping: 22\n  topsCostCpu:\n",
        );
        for index in 0..12 {
            write!(
                payload,
                "    - pid: {}\n      cpu: {}.5\n      memory: {}\n      command: worker-{}\n",
                100 + index,
                index,
                1024 + index,
                index
            )
            .expect("CPU fixture should render");
        }
        payload.push_str("  topsCostMemory:\n");
        for index in (0..12).rev() {
            write!(
                payload,
                "    - pid: {}\n      cpu: {}.5\n      memory: {}\n      command: worker-{}\n",
                100 + index,
                index,
                1024 + index,
                index
            )
            .expect("memory fixture should render");
        }

        let stats = parse_server_stats(&payload).expect("process payload should parse");
        let process = stats.process.expect("process section should parse");

        assert_eq!(process.top_cpu.len(), 12);
        assert_eq!(process.top_memory.len(), 12);
        assert_eq!(
            process.top_cpu[11],
            ProcessEntry::new(111, 11.5, 1035, "worker-11")
        );
        assert_eq!(
            process.top_memory[0],
            ProcessEntry::new(111, 11.5, 1035, "worker-11")
        );
        assert_eq!(process.top_memory[11].pid, 100);
    }

    fn filter_fixture() -> Vec<ProcessEntry> {
        vec![
            ProcessEntry::new(12, 1.0, 10, "FireFox"),
            ProcessEntry::new(112, 2.0, 20, "database"),
            ProcessEntry::new(212, 3.0, 30, "FIREFOX-helper"),
            ProcessEntry::new(13, 4.0, 40, "pid-12-helper"),
            ProcessEntry::new(42, 5.0, 50, "服务进程"),
        ]
    }

    #[test]
    fn filtered_process_indices_matches_name_ascii_case_insensitively_and_exact_pid() {
        let entries = filter_fixture();

        assert_eq!(
            filtered_process_indices(&entries, "firefox", 100),
            vec![0, 2]
        );
        assert_eq!(filtered_process_indices(&entries, "12", 100), vec![0, 3]);
        assert_eq!(filtered_process_indices(&entries, "0012", 100), vec![0]);
        assert_eq!(filtered_process_indices(&entries, "服务", 100), vec![4]);
        assert!(filtered_process_indices(&entries, "missing", 100).is_empty());
    }

    #[test]
    fn filtered_process_indices_trims_query_and_honors_display_limits() {
        let entries = filter_fixture();

        assert_eq!(
            filtered_process_indices(&entries, "  firefox  ", 100),
            vec![0, 2]
        );
        assert!(filtered_process_indices(&entries, "", 0).is_empty());
        assert_eq!(filtered_process_indices(&entries, "", 1), vec![0]);
        assert_eq!(filtered_process_indices(&entries, "", 3), vec![0, 1, 2]);
        assert_eq!(
            filtered_process_indices(&entries, "", 100),
            vec![0, 1, 2, 3, 4]
        );
    }

    #[test]
    fn normalized_process_limit_rejects_invalid_input_and_clamps_numeric_input() {
        assert_eq!(normalized_process_limit("", 7), 7);
        assert_eq!(normalized_process_limit("invalid", 7), 7);
        assert_eq!(normalized_process_limit("-1", 7), 7);
        assert_eq!(normalized_process_limit("+1", 7), 7);
        assert_eq!(normalized_process_limit("999999999999999999999999", 7), 7);
        assert_eq!(normalized_process_limit("0", 7), 1);
        assert_eq!(normalized_process_limit("1", 7), 1);
        assert_eq!(normalized_process_limit(" 25 ", 7), 25);
        assert_eq!(normalized_process_limit("1001", 7), 1000);
    }

    #[test]
    fn sample_cpu_usage_computes_total_and_per_core_percentages() {
        let previous = vec![
            CpuSnapshot::new("cpu", 100, 40, 860, 1000),
            CpuSnapshot::new("cpu0", 50, 20, 430, 500),
            CpuSnapshot::new("cpu1", 50, 20, 430, 500),
        ];
        let current = vec![
            CpuSnapshot::new("cpu", 130, 60, 910, 1100),
            CpuSnapshot::new("cpu0", 70, 30, 450, 550),
            CpuSnapshot::new("cpu1", 60, 30, 460, 550),
        ];

        let sampled = sample_cpu_usage(&previous, &current);

        assert_eq!(sampled.total_percent.round() as i32, 50);
        assert_eq!(sampled.cores.len(), 2);
        assert_eq!(sampled.cores[0].name, "cpu0");
        assert_eq!(sampled.cores[0].percent.round() as i32, 60);
        assert_eq!(sampled.cores[1].percent.round() as i32, 40);
    }

    #[test]
    fn parse_server_stats_keeps_total_cpu_snapshot_with_scientific_notation() {
        let previous = parse_server_stats(
            r#"
time:
  timestamp: 1
cpu:
  snapshot:
    - name: "cpu"
      loadUser: 90851036
      loadSystem: 231738113
      loadIdle: 5141899108
      loadTotal: 5.464488257e+09
    - name: "cpu0"
      loadUser: 12295114
      loadSystem: 31524889
      loadIdle: 411583038
      loadTotal: 455719704
"#,
        )
        .expect("previous payload should parse");
        let current = parse_server_stats(
            r#"
time:
  timestamp: 2
cpu:
  snapshot:
    - name: "cpu"
      loadUser: 90852036
      loadSystem: 231739113
      loadIdle: 5141899208
      loadTotal: 5.464490357e+09
    - name: "cpu0"
      loadUser: 12295214
      loadSystem: 31524989
      loadIdle: 411583138
      loadTotal: 455720004
"#,
        )
        .expect("current payload should parse");

        let sampled = sample_cpu_usage(&previous.cpu_snapshots, &current.cpu_snapshots);

        assert!(
            previous
                .cpu_snapshots
                .iter()
                .any(|snapshot| snapshot.name == "cpu")
        );
        assert!(
            current
                .cpu_snapshots
                .iter()
                .any(|snapshot| snapshot.name == "cpu")
        );
        assert!(sampled.total_percent > 0.0);
    }

    #[test]
    fn parse_server_stats_reads_per_device_gpu_metrics() {
        let stats = parse_server_stats(
            r#"
accelerators:
  - vendor: "nvidia"
    index: 0
    name: "NVIDIA A100-SXM4-40GB"
    utilizationPercent: 42.5
    memoryUsedMiB: 10240
    memoryTotalMiB: 40960
    temperatureC: 51
    powerWatts: 120.5
  - vendor: "nvidia"
    index: 1
    name: "NVIDIA A100-SXM4-40GB"
    utilizationPercent: 0
    memoryUsedMiB: 0
    memoryTotalMiB: 40960
"#,
        )
        .expect("GPU payload should parse");

        assert_eq!(stats.accelerators.len(), 2);
        let first = &stats.accelerators[0];
        assert_eq!(first.vendor, AcceleratorVendor::Nvidia);
        assert_eq!(first.index, 0);
        assert_eq!(first.name, "NVIDIA A100-SXM4-40GB");
        assert_eq!(first.utilization_percent, Some(42.5));
        assert_eq!(first.memory_percent(), Some(25.0));
        assert_eq!(first.temperature_c, Some(51.0));
        assert_eq!(first.power_watts, Some(120.5));
        assert_eq!(stats.accelerators[1].index, 1);
    }

    #[test]
    fn parse_server_stats_reads_ascend_npu_metrics() {
        let stats = parse_server_stats(
            r#"
accelerators:
  - vendor: "ascend"
    index: 3
    name: "Ascend 910B2"
    utilizationPercent: 81
    memoryUsedMiB: 1221
    memoryTotalMiB: 65536
    temperatureC: 46
    powerWatts: 69
"#,
        )
        .expect("NPU payload should parse");

        assert_eq!(stats.accelerators.len(), 1);
        let npu = &stats.accelerators[0];
        assert_eq!(npu.vendor, AcceleratorVendor::Ascend);
        assert_eq!(npu.index, 3);
        assert_eq!(npu.name, "Ascend 910B2");
        assert_eq!(npu.utilization_percent, Some(81.0));
        assert_eq!(npu.memory_used_mib, Some(1221));
        assert_eq!(npu.memory_total_mib, Some(65536));
    }

    #[test]
    fn malformed_accelerator_rows_do_not_break_other_server_stats() {
        let stats = parse_server_stats(
            r#"
memory:
  total: 2048
  free: 512
  used: 1024
  buffcache: 512
  swapTotal: 0
  swapUsed: 0
  swapFree: 0
accelerators:
  - vendor: "nvidia"
    index: 0
    name: ""
  - vendor: "unknown"
    index: 1
    name: "Mystery device"
  - vendor: "ascend"
    index: nope
    name: "Ascend 910B"
"#,
        )
        .expect("malformed accelerator rows should be ignored");

        assert!(stats.accelerators.is_empty());
        assert_eq!(stats.memory.expect("memory should still parse").total, 2048);
    }

    #[test]
    fn accelerator_collection_is_optional_and_time_bounded() {
        assert!(REMOTE_MONITOR_SCRIPT.contains("command -v nvidia-smi"));
        assert!(REMOTE_MONITOR_SCRIPT.contains("command -v npu-smi"));
        assert!(
            REMOTE_MONITOR_SCRIPT
                .contains("run_with_timeout nvidia-smi --query-gpu=index,name,utilization.gpu")
        );
        assert!(REMOTE_MONITOR_SCRIPT.contains("run_with_timeout npu-smi info"));
        assert!(REMOTE_MONITOR_SCRIPT.contains("if [ -n \"$nvidia_output\" ]"));
        assert!(REMOTE_MONITOR_SCRIPT.contains("if [ -n \"$npu_output\" ]"));
    }

    #[test]
    fn monitor_tabs_use_a_compact_terminal_palette() {
        let source = include_str!("server_monitor_panel.rs");
        let tabs = source
            .split("fn render_monitor_tabs")
            .nth(1)
            .and_then(|source| source.split("fn render_metrics").next())
            .expect("monitor tab renderer should exist");

        assert!(!tabs.contains("TabBar::new"));
        assert!(tabs.contains("server-monitor-tab-{id}"));
        for variant in ["MonitorTab::Overview", "MonitorTab::Gpu", "MonitorTab::Npu"] {
            assert!(tabs.contains(variant));
        }
        assert!(tabs.contains("ButtonCustomVariant::new(cx)"));
        assert!(tabs.contains("self.colors.muted_foreground"));
        assert!(tabs.contains("self.colors.accent.opacity"));
        assert!(source.contains("fn render_active_monitor_tab"));
    }

    #[test]
    fn sample_network_rates_uses_interval_and_total_delta() {
        let previous = NetworkTotals::new(vec![("eth0", 1_000, 2_000), ("ens5", 2_000, 4_000)]);
        let current = NetworkTotals::new(vec![("eth0", 1_900, 2_300), ("ens5", 2_300, 5_200)]);

        let sampled = sample_network_rates(&previous, &current, 2.0);

        assert_eq!(sampled.rx_bytes_per_sec.round() as i32, 600);
        assert_eq!(sampled.tx_bytes_per_sec.round() as i32, 750);
        assert_eq!(sampled.rx_delta, 1_200);
        assert_eq!(sampled.tx_delta, 1_500);
    }

    #[test]
    fn sample_network_rates_preserves_subsecond_probe_interval() {
        let previous = NetworkTotals::new(vec![("eth0", 1_000, 2_000)]);
        let current = NetworkTotals::new(vec![("eth0", 1_250, 2_500)]);

        let sampled = sample_network_rates(&previous, &current, 0.25);

        assert_eq!(sampled.rx_bytes_per_sec, 1_000.0);
        assert_eq!(sampled.tx_bytes_per_sec, 2_000.0);
    }

    #[test]
    fn push_history_point_keeps_latest_points_only() {
        let mut history = vec![10.0, 20.0, 30.0];

        push_history_point(&mut history, 40.0, HistoryLimit::new(3));

        assert_eq!(history, vec![20.0, 30.0, 40.0]);
    }

    #[test]
    fn history_points_keep_cpu_chart_domain_non_degenerate() {
        let points = history_points(&[0.0, 0.0, 0.0]);

        assert_eq!(points.len(), 3);
        assert!(points.iter().all(|point| point.value == 0.0));
        assert!(points.iter().all(|point| point.ceiling == 100.0));
    }

    #[test]
    fn history_tick_margin_scales_down_dense_axes() {
        assert_eq!(history_tick_margin(0), 1);
        assert_eq!(history_tick_margin(6), 1);
        assert_eq!(history_tick_margin(7), 2);
        assert_eq!(history_tick_margin(30), 5);
    }

    #[test]
    fn process_entry_and_memory_stats_support_partial_linux_payloads() {
        let process = ProcessEntry::new(1234, 1.5, 2048, "python worker");
        let memory = MemoryStats::new(1024, 128, 512, 384, 0, 0, 0);

        assert_eq!(process.command, "python worker");
        assert_eq!(memory.used_percent().round() as i32, 50);
    }

    #[test]
    fn collect_command_streams_script_via_session_stdin() {
        let command = build_collect_command("session-12'34");

        assert_eq!(
            command, "sh -s -- --session 'session-12'\"'\"'34'",
            "采集必须通过 sh -s 会话推送，不再引用远端脚本路径"
        );
        assert!(
            !command.contains("onetcli-monitor"),
            "采集命令不得依赖写入主机的 legacy 目录"
        );
    }

    #[test]
    fn legacy_cleanup_command_only_targets_helper_dir() {
        assert_eq!(
            build_legacy_cleanup_command(),
            "rm -rf $HOME/.onetcli-monitor"
        );
    }

    #[test]
    fn session_push_contract_keeps_monitor_script_off_remote_disk() {
        let source = include_str!("server_monitor_panel.rs");
        let deploy_marker = ["chmod", "700"].join(" ");
        assert!(
            !source.contains(&deploy_marker),
            "不得保留向远端部署 collect.sh 的写入逻辑"
        );
        assert!(source.contains("sh -s"), "采集必须走 sh -s 会话推送");
    }

    #[test]
    fn process_lists_do_not_chain_scroll_to_monitor_panel() {
        let source = include_str!("server_monitor_panel.rs");
        let process_lists = source
            .split("fn render_process_lists")
            .nth(1)
            .and_then(|source| source.split("fn render_process_column").next())
            .expect("process list renderer should exist");

        assert!(
            process_lists.contains(".on_scroll(|_, _, cx| cx.stop_propagation())"),
            "进程列表应消费滚轮事件，避免同时滚动外层监控面板"
        );
    }

    /// 监控面板是终端侧边栏的一部分，内联文字必须用终端配色：
    /// 浅色应用主题 + 深色终端主题时，应用主题的 muted_foreground 会落在
    /// 深色卡片上变成低对比度的灰字（用户反馈的「侧边栏主题色错乱」）。
    #[test]
    fn neutral_text_uses_terminal_colors() {
        // 断言只看 UI 源码段，避免把测试里的字面量自身算成命中。
        let source = include_str!("server_monitor_panel.rs");
        let source = source.split("\nmod tests {").next().unwrap_or(source);
        assert!(
            !source.contains("text_color(cx.theme().muted_foreground)"),
            "次要文字应使用 TerminalColors.muted_foreground"
        );
        assert!(
            source.contains(
                "fn placeholder(message: impl Into<SharedString>, colors: &TerminalColors)"
            )
        );
        assert!(
            source.contains(
                "fn render_cpu_core_grid(cores: &[CpuUsageCore], colors: &TerminalColors)"
            )
        );
        assert!(
            source.contains("fn render_cpu_history_chart(values: &[f64], colors: &TerminalColors)")
        );
    }
}
