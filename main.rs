//! chrome-ecore: Process Lasso-style control for chrome.exe only.
//!
//! Keeps every chrome.exe process on chosen CPU cores (the E-cores by default) and lowers its
//! priority, I/O priority, memory priority and power (EcoQoS). Optionally uses CPU Sets instead
//! of hard affinity, gives Chrome a normal profile while it is the window in front, trims its
//! RAM, logs to a file, and starts hidden at login. Only chrome.exe is ever touched.
//! Windows only.

use std::collections::HashSet;
use std::env;
use std::ffi::c_void;
use std::fs;
use std::io::Write;
use std::mem::{size_of, zeroed};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::process::exit;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::OnceLock;
use std::thread::sleep;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, SetLastError, BOOL, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS,
    ERROR_FILE_NOT_FOUND, ERROR_INVALID_PARAMETER, HANDLE, INVALID_HANDLE_VALUE, SYSTEMTIME,
    WAIT_OBJECT_0,
};
use windows_sys::Win32::System::Console::{
    SetConsoleCtrlHandler, CTRL_CLOSE_EVENT, CTRL_LOGOFF_EVENT, CTRL_SHUTDOWN_EVENT,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows_sys::Win32::System::ProcessStatus::{
    K32EmptyWorkingSet, K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteKeyValueW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
    KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ,
};
use windows_sys::Win32::System::SystemInformation::{
    GetLocalTime, GetSystemCpuSetInformation, GlobalMemoryStatusEx, MEMORYSTATUSEX,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, CreateMutexW, CreateProcessW, GetCurrentProcess, GetPriorityClass,
    GetProcessAffinityMask, GetProcessDefaultCpuSets, GetProcessInformation, OpenEventW,
    OpenProcess, ProcessMemoryPriority, ProcessPowerThrottling, SetEvent, SetPriorityClass,
    SetProcessAffinityMask, SetProcessDefaultCpuSets, SetProcessInformation, WaitForSingleObject,
    ABOVE_NORMAL_PRIORITY_CLASS, BELOW_NORMAL_PRIORITY_CLASS, CREATE_NEW_PROCESS_GROUP,
    DETACHED_PROCESS, EVENT_MODIFY_STATE, HIGH_PRIORITY_CLASS, IDLE_PRIORITY_CLASS,
    MEMORY_PRIORITY_BELOW_NORMAL, MEMORY_PRIORITY_INFORMATION, MEMORY_PRIORITY_LOW,
    MEMORY_PRIORITY_MEDIUM, MEMORY_PRIORITY_NORMAL, MEMORY_PRIORITY_VERY_LOW,
    NORMAL_PRIORITY_CLASS, PROCESS_INFORMATION, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
    PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_STATE,
    PROCESS_QUERY_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_INFORMATION,
    PROCESS_SET_LIMITED_INFORMATION, PROCESS_SET_QUOTA, PROCESS_VM_READ, STARTUPINFOW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

/// The only executable name this program will ever touch.
const TARGET: &str = "chrome.exe";

const EXEC: u32 = PROCESS_POWER_THROTTLING_EXECUTION_SPEED;

/// ProcessIoPriority information class (NtSetInformationProcess / NtQueryInformationProcess).
const PROCESS_IO_PRIORITY: i32 = 33;
const IO_VERY_LOW: u32 = 0;
const IO_LOW: u32 = 1;
const IO_NORMAL: u32 = 2;

const MUTEX_NAME: &str = "Local\\chrome-ecore-instance";
const STOP_EVENT: &str = "Local\\chrome-ecore-stop";
const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const RUN_VALUE: &str = "chrome-ecore";
const CONFIG_NAME: &str = "chrome-ecore.ini";
const LOG_NAME: &str = "chrome-ecore.log";
const LOG_MAX_BYTES: u64 = 512 * 1024;

static QUIET: AtomicBool = AtomicBool::new(false);
static STOP: AtomicBool = AtomicBool::new(false);
static DONE: AtomicBool = AtomicBool::new(false);
static STOP_EVT: AtomicUsize = AtomicUsize::new(0);
static LOG_PATH: OnceLock<PathBuf> = OnceLock::new();

/// Console only (silent in the hidden copy).
macro_rules! say {
    ($($arg:tt)*) => {
        if !QUIET.load(Ordering::Relaxed) {
            println!($($arg)*);
        }
    };
}

/// Console and log file.
macro_rules! note {
    ($($arg:tt)*) => {{
        let m = format!($($arg)*);
        if !QUIET.load(Ordering::Relaxed) {
            println!("{m}");
        }
        log_line(&m);
    }};
}

/// Console (stderr) and log file.
macro_rules! warn_ {
    ($($arg:tt)*) => {{
        let m = format!($($arg)*);
        if !QUIET.load(Ordering::Relaxed) {
            eprintln!("{m}");
        }
        log_line(&m);
    }};
}

const HELP: &str = "\
chrome-ecore - Process Lasso-style control for chrome.exe only

USAGE: chrome-ecore [options]

Settings (each can also be written in chrome-ecore.ini next to the exe, e.g. 'priority = idle'):
  -a, --affinity <mask>   hex (0xF0) or decimal CPU mask. Default: auto-detected E-cores
  -c, --cores <list>      CPU list instead of a mask, e.g. 4-7 or 4,5,6,7
      --mode <m>          affinity (hard, default) | cpuset (soft CPU Sets) | both
  -p, --priority <level>  idle | below | normal | above | high | keep   (default: keep)
      --io <level>        very-low | low | normal | keep                (default: keep)
  -m, --memory <level>    very-low | low | medium | below-normal | normal | keep   (default: keep)
  -e, --eco               Efficiency mode (EcoQoS): lower CPU speed, E-core friendly
  -l, --lowest            preset: E-cores + idle priority + very-low I/O + very-low memory + eco
                          (--affinity, --cores, --priority, --io and --memory still override their part)
      --boost             while a Chrome window is in front, use a normal profile (all CPUs, normal
                          priority/I/O/memory, default power); back to your settings when it is not
      --boost-cores <l>   CPUs used while Chrome is in front (default: all)
      --boost-priority <level>  priority while Chrome is in front (default: normal)
      --trim <MB>         every --trim-every seconds, trim the RAM of Chrome processes using more
                          than <MB> (0 = off). Only while Chrome is NOT the window in front
      --trim-every <sec>  trim interval (default 30)
      --trim-ram <pct>    only trim while total system RAM use is at least <pct> percent (default 0)
  -i, --interval <ms>     scan interval in ms (default 500, 100 to 3600000)
      --log <file|off>    write a log (default: chrome-ecore.log next to the exe when --hide is used)
      --hide              run in the background with no window (stop it with --stop)
      --keep-on-exit      do not undo the settings when the program stops
      --no-<flag>         turn a flag off, e.g. --no-hide (flags: eco, lowest, boost, hide, keep-on-exit)

Actions:
  (none)                  run and keep applying the settings to Chrome
  -o, --once              apply once to the running Chrome processes, then exit
  -r, --restore           undo: all CPUs, normal priority/I/O/memory, default power; then exit
      --stop              stop a running copy (it undoes the settings unless keep-on-exit is set)
      --install           save the settings to chrome-ecore.ini and start hidden at Windows login
      --uninstall         remove the start-at-login entry
      --write-config      save the settings to chrome-ecore.ini and exit
      --info              show detected CPUs, the E-core mask and whether it is running
      --config <path>     use another config file
      --no-config         ignore the config file
  -h, --help              show this help

chrome-ecore itself runs at below-normal priority in Efficiency mode.
";

fn fail(msg: &str) -> ! {
    eprintln!("error: {msg}");
    log_line(&format!("error: {msg}"));
    exit(1);
}

// ---------- settings ----------

#[derive(Clone, Copy, PartialEq, Debug)]
enum Eco {
    /// Do not touch power throttling.
    Keep,
    /// Efficiency mode on.
    On,
    /// Give control back to Windows.
    Default,
}

#[derive(Clone, Copy, PartialEq, Debug, Default)]
enum Mode {
    /// Hard CPU affinity.
    #[default]
    Affinity,
    /// Soft CPU Sets.
    CpuSet,
    /// Both.
    Both,
}

/// One logical CPU (group 0).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Cpu {
    /// CPU Set id (what SetProcessDefaultCpuSets wants).
    id: u32,
    /// Logical processor index (the bit in an affinity mask).
    index: u32,
    /// Efficiency class. Higher = faster core.
    class: u8,
}

/// What is applied to each Chrome process. `None` = leave that setting alone.
#[derive(Clone, Debug, PartialEq)]
struct Profile {
    affinity: Option<usize>,
    /// Sorted CPU Set ids. An empty list clears the process's CPU Sets.
    cpuset: Option<Vec<u32>>,
    prio: Option<u32>,
    io: Option<u32>,
    mem: Option<u32>,
    eco: Eco,
}

#[derive(Clone, Copy)]
struct Levels {
    prio: Option<u32>,
    io: Option<u32>,
    mem: Option<u32>,
    eco: Eco,
}

/// Everything the user can set. `None` = not set by the user.
/// For priority/io/memory, `Some(None)` means an explicit "keep".
#[derive(Default, Clone, Debug, PartialEq)]
struct Settings {
    affinity: Option<usize>,
    prio: Option<Option<u32>>,
    io: Option<Option<u32>>,
    mem: Option<Option<u32>>,
    mode: Option<Mode>,
    eco: bool,
    lowest: bool,
    boost: bool,
    hide: bool,
    keep_on_exit: bool,
    boost_cores: Option<usize>,
    boost_prio: Option<Option<u32>>,
    trim_mb: Option<u64>,
    trim_every: Option<u64>,
    trim_ram: Option<u64>,
    interval_ms: Option<u64>,
    log: Option<String>,
}

/// Settings with defaults and presets resolved.
struct Runtime {
    mask: usize,
    mode: Mode,
    profile: Profile,
    boost: Option<Profile>,
    interval_ms: u64,
    trim_bytes: Option<usize>,
    trim_every: u64,
    trim_ram: u32,
    keep_on_exit: bool,
    hide: bool,
    log: Option<PathBuf>,
}

#[derive(PartialEq)]
enum Action {
    Run,
    Info,
    Once,
    Restore,
    Stop,
    Install,
    Uninstall,
    WriteConfig,
}

const VALUE_OPTS: [&str; 14] = [
    "affinity",
    "cores",
    "mode",
    "priority",
    "io",
    "memory",
    "interval",
    "trim",
    "trim-every",
    "trim-ram",
    "boost-cores",
    "boost-priority",
    "log",
    "config",
];
const BOOL_OPTS: [&str; 5] = ["eco", "lowest", "boost", "hide", "keep-on-exit"];

// ---------- argument parsing ----------

fn parse_mask(s: &str) -> Result<usize, String> {
    let t = s.trim();
    let r = match t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        Some(h) => usize::from_str_radix(h, 16),
        None => t.parse::<usize>(),
    };
    r.map_err(|_| format!("bad affinity mask: {s}"))
}

fn parse_cores(s: &str) -> Result<usize, String> {
    let bad = || format!("bad core list: {s}");
    let mut mask = 0usize;
    for part in s.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let (lo, hi) = match part.split_once('-') {
            Some((a, b)) => (
                a.trim().parse::<u32>().map_err(|_| bad())?,
                b.trim().parse::<u32>().map_err(|_| bad())?,
            ),
            None => {
                let n = part.parse::<u32>().map_err(|_| bad())?;
                (n, n)
            }
        };
        if lo > hi || hi >= usize::BITS {
            return Err(bad());
        }
        for i in lo..=hi {
            mask |= 1usize << i;
        }
    }
    if mask == 0 {
        return Err(bad());
    }
    Ok(mask)
}

/// Returns Ok(None) for "keep" (leave Chrome's own priority alone).
fn parse_priority(s: &str) -> Result<Option<u32>, String> {
    match s.trim().to_ascii_lowercase().as_str() {
        "keep" => Ok(None),
        "idle" | "low" => Ok(Some(IDLE_PRIORITY_CLASS)),
        "below" | "belownormal" | "below-normal" => Ok(Some(BELOW_NORMAL_PRIORITY_CLASS)),
        "normal" => Ok(Some(NORMAL_PRIORITY_CLASS)),
        "above" | "abovenormal" | "above-normal" => Ok(Some(ABOVE_NORMAL_PRIORITY_CLASS)),
        "high" => Ok(Some(HIGH_PRIORITY_CLASS)),
        _ => Err(format!(
            "bad priority '{s}' (use idle, below, normal, above, high, keep)"
        )),
    }
}

/// Returns Ok(None) for "keep".
fn parse_memory(s: &str) -> Result<Option<u32>, String> {
    match s.trim().to_ascii_lowercase().as_str() {
        "keep" => Ok(None),
        "very-low" | "verylow" | "lowest" => Ok(Some(MEMORY_PRIORITY_VERY_LOW)),
        "low" => Ok(Some(MEMORY_PRIORITY_LOW)),
        "medium" => Ok(Some(MEMORY_PRIORITY_MEDIUM)),
        "below" | "belownormal" | "below-normal" => Ok(Some(MEMORY_PRIORITY_BELOW_NORMAL)),
        "normal" => Ok(Some(MEMORY_PRIORITY_NORMAL)),
        _ => Err(format!(
            "bad memory level '{s}' (use very-low, low, medium, below-normal, normal, keep)"
        )),
    }
}

/// Returns Ok(None) for "keep".
fn parse_io(s: &str) -> Result<Option<u32>, String> {
    match s.trim().to_ascii_lowercase().as_str() {
        "keep" => Ok(None),
        "very-low" | "verylow" | "lowest" => Ok(Some(IO_VERY_LOW)),
        "low" => Ok(Some(IO_LOW)),
        "normal" => Ok(Some(IO_NORMAL)),
        _ => Err(format!("bad I/O level '{s}' (use very-low, low, normal, keep)")),
    }
}

fn parse_mode(s: &str) -> Result<Mode, String> {
    match s.trim().to_ascii_lowercase().as_str() {
        "affinity" | "hard" => Ok(Mode::Affinity),
        "cpuset" | "cpusets" | "cpu-set" | "cpu-sets" | "soft" => Ok(Mode::CpuSet),
        "both" => Ok(Mode::Both),
        _ => Err(format!("bad mode '{s}' (use affinity, cpuset, both)")),
    }
}

fn parse_bool(val: Option<&str>) -> Result<bool, String> {
    match val {
        None => Ok(true),
        Some(v) => match v.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "on" | "yes" => Ok(true),
            "0" | "false" | "off" | "no" => Ok(false),
            _ => Err(format!("bad on/off value '{v}'")),
        },
    }
}

fn parse_u64(v: &str, what: &str) -> Result<u64, String> {
    v.trim().parse::<u64>().map_err(|_| format!("bad {what}: {v}"))
}

fn prio_label(p: Option<u32>) -> &'static str {
    match p {
        None => "keep",
        Some(IDLE_PRIORITY_CLASS) => "idle",
        Some(BELOW_NORMAL_PRIORITY_CLASS) => "below",
        Some(NORMAL_PRIORITY_CLASS) => "normal",
        Some(ABOVE_NORMAL_PRIORITY_CLASS) => "above",
        Some(HIGH_PRIORITY_CLASS) => "high",
        Some(_) => "custom",
    }
}

fn mem_label(m: Option<u32>) -> &'static str {
    match m {
        None => "keep",
        Some(MEMORY_PRIORITY_VERY_LOW) => "very-low",
        Some(MEMORY_PRIORITY_LOW) => "low",
        Some(MEMORY_PRIORITY_MEDIUM) => "medium",
        Some(MEMORY_PRIORITY_BELOW_NORMAL) => "below-normal",
        Some(MEMORY_PRIORITY_NORMAL) => "normal",
        Some(_) => "custom",
    }
}

fn io_label(i: Option<u32>) -> &'static str {
    match i {
        None => "keep",
        Some(IO_VERY_LOW) => "very-low",
        Some(IO_LOW) => "low",
        Some(IO_NORMAL) => "normal",
        Some(_) => "custom",
    }
}

fn mode_label(m: Mode) -> &'static str {
    match m {
        Mode::Affinity => "affinity",
        Mode::CpuSet => "cpuset",
        Mode::Both => "both",
    }
}

/// Sets one setting by its long name. Used for both the config file and the command line.
/// `val` is None for a bare flag such as `--eco`.
fn set_opt(s: &mut Settings, key: &str, val: Option<&str>) -> Result<(), String> {
    let need = |name: &str| val.ok_or_else(|| format!("--{name} needs a value"));
    match key {
        "affinity" => s.affinity = Some(parse_mask(need(key)?)?),
        "cores" => s.affinity = Some(parse_cores(need(key)?)?),
        "mode" => s.mode = Some(parse_mode(need(key)?)?),
        "priority" => s.prio = Some(parse_priority(need(key)?)?),
        "io" => s.io = Some(parse_io(need(key)?)?),
        "memory" => s.mem = Some(parse_memory(need(key)?)?),
        "interval" => s.interval_ms = Some(parse_u64(need(key)?, "interval")?),
        "trim" => {
            let v = need(key)?;
            s.trim_mb = Some(if v.trim().eq_ignore_ascii_case("off") {
                0
            } else {
                parse_u64(v, "trim size (MB)")?
            });
        }
        "trim-every" => s.trim_every = Some(parse_u64(need(key)?, "trim interval")?),
        "trim-ram" => s.trim_ram = Some(parse_u64(need(key)?, "RAM percent")?),
        "boost-cores" => s.boost_cores = Some(parse_cores(need(key)?)?),
        "boost-priority" => s.boost_prio = Some(parse_priority(need(key)?)?),
        "log" => {
            let v = need(key)?.trim();
            if v.is_empty() {
                return Err("--log needs a file name or 'off'".to_string());
            }
            s.log = Some(v.to_string());
        }
        "eco" => s.eco = parse_bool(val)?,
        "lowest" => s.lowest = parse_bool(val)?,
        "boost" => s.boost = parse_bool(val)?,
        "hide" => s.hide = parse_bool(val)?,
        "keep-on-exit" => s.keep_on_exit = parse_bool(val)?,
        _ => return Err(format!("unknown setting '{key}' (see --help)")),
    }
    Ok(())
}

/// Cuts a trailing comment that starts with " #" or a tab and "#".
fn strip_comment(v: &str) -> &str {
    let cut = [v.find(" #"), v.find("\t#")].into_iter().flatten().min();
    match cut {
        Some(i) => &v[..i],
        None => v,
    }
}

/// Reads `key = value` lines (# or ; at the start of a line is a comment) into `s`.
fn load_ini(s: &mut Settings, text: &str) -> Result<(), String> {
    let text = text.trim_start_matches('\u{feff}');
    for (n, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        let (k, v) = line
            .split_once('=')
            .ok_or_else(|| format!("config line {}: expected 'key = value'", n + 1))?;
        let key = k.trim().to_ascii_lowercase();
        let val = strip_comment(v).trim();
        set_opt(s, &key, Some(val)).map_err(|e| format!("config line {}: {e}", n + 1))?;
    }
    Ok(())
}

fn to_ini(s: &Settings) -> String {
    let mut o = String::from("# chrome-ecore settings (same names as the command-line options)\n");
    if let Some(m) = s.affinity {
        o += &format!("affinity = 0x{m:X}\n");
    }
    if let Some(m) = s.mode {
        o += &format!("mode = {}\n", mode_label(m));
    }
    if let Some(p) = s.prio {
        o += &format!("priority = {}\n", prio_label(p));
    }
    if let Some(i) = s.io {
        o += &format!("io = {}\n", io_label(i));
    }
    if let Some(m) = s.mem {
        o += &format!("memory = {}\n", mem_label(m));
    }
    if s.eco {
        o += "eco = true\n";
    }
    if s.lowest {
        o += "lowest = true\n";
    }
    if s.boost {
        o += "boost = true\n";
    }
    if let Some(m) = s.boost_cores {
        o += &format!("boost-cores = {}\n", fmt_cores(m));
    }
    if let Some(p) = s.boost_prio {
        o += &format!("boost-priority = {}\n", prio_label(p));
    }
    if let Some(t) = s.trim_mb {
        o += &format!("trim = {t}\n");
    }
    if let Some(t) = s.trim_every {
        o += &format!("trim-every = {t}\n");
    }
    if let Some(t) = s.trim_ram {
        o += &format!("trim-ram = {t}\n");
    }
    if let Some(i) = s.interval_ms {
        o += &format!("interval = {i}\n");
    }
    if let Some(l) = &s.log {
        o += &format!("log = {l}\n");
    }
    if s.hide {
        o += "hide = true\n";
    }
    if s.keep_on_exit {
        o += "keep-on-exit = true\n";
    }
    o
}

fn check_mask(mask: usize, sys: usize) -> Result<usize, String> {
    if mask == 0 || mask & !sys != 0 {
        Err(format!(
            "mask 0x{mask:X} is not valid here (allowed bits: 0x{sys:X})"
        ))
    } else {
        Ok(mask)
    }
}

/// Builds the profile for a CPU mask, honouring the affinity / CPU Sets mode.
fn make_profile(
    mask: usize,
    mode: Mode,
    topo: &[Cpu],
    sys: usize,
    lv: Levels,
) -> Result<Profile, String> {
    let affinity = if mode != Mode::CpuSet { Some(mask) } else { None };
    let cpuset = if mode != Mode::Affinity {
        let ids = if mask == sys {
            Vec::new() // all CPUs: clear the sets and let Windows decide
        } else {
            mask_to_ids(mask, topo)
        };
        if ids.is_empty() && mask != sys {
            return Err(
                "cannot map these CPUs to CPU Sets on this system; use --mode affinity".to_string(),
            );
        }
        Some(ids)
    } else {
        None
    };
    Ok(Profile {
        affinity,
        cpuset,
        prio: lv.prio,
        io: lv.io,
        mem: lv.mem,
        eco: lv.eco,
    })
}

fn resolve(s: &Settings, topo: &[Cpu], sys: usize) -> Result<Runtime, String> {
    let mask = match s.affinity {
        Some(m) => m,
        None => auto_e_mask(topo).ok_or_else(|| {
            "no E-cores detected; set 'cores' or 'affinity' (see --info)".to_string()
        })?,
    };
    let mask = check_mask(mask, sys)?;
    let mode = s.mode.unwrap_or_default();

    let prio = match s.prio {
        Some(p) => p,
        None if s.lowest => Some(IDLE_PRIORITY_CLASS),
        None => None,
    };
    let io = match s.io {
        Some(i) => i,
        None if s.lowest => Some(IO_VERY_LOW),
        None => None,
    };
    let mem = match s.mem {
        Some(m) => m,
        None if s.lowest => Some(MEMORY_PRIORITY_VERY_LOW),
        None => None,
    };
    let eco = if s.eco || s.lowest { Eco::On } else { Eco::Keep };
    let profile = make_profile(mask, mode, topo, sys, Levels { prio, io, mem, eco })?;

    let boost = if s.boost {
        let bmask = check_mask(s.boost_cores.unwrap_or(sys), sys)?;
        let bprio = match s.boost_prio {
            Some(p) => p,
            None => Some(NORMAL_PRIORITY_CLASS),
        };
        Some(make_profile(
            bmask,
            mode,
            topo,
            sys,
            Levels {
                prio: bprio,
                io: Some(IO_NORMAL),
                mem: Some(MEMORY_PRIORITY_NORMAL),
                eco: Eco::Default,
            },
        )?)
    } else {
        None
    };

    let log = match &s.log {
        Some(v) if v.eq_ignore_ascii_case("off") => None,
        Some(v) => Some(PathBuf::from(v)),
        None if s.hide => Some(default_log_path()),
        None => None,
    };

    Ok(Runtime {
        mask,
        mode,
        profile,
        boost,
        interval_ms: s.interval_ms.unwrap_or(500).clamp(100, 3_600_000),
        trim_bytes: s
            .trim_mb
            .filter(|&m| m > 0)
            .map(|m| (m as usize).saturating_mul(1024 * 1024)),
        trim_every: s.trim_every.unwrap_or(30).max(5),
        trim_ram: s.trim_ram.unwrap_or(0).min(100) as u32,
        keep_on_exit: s.keep_on_exit,
        hide: s.hide,
        log,
    })
}

/// Plain defaults, used by --restore and when the program stops.
/// `cpusets`: also clear the processes' CPU Sets.
fn restore_profile(sys: usize, cpusets: bool) -> Profile {
    Profile {
        affinity: Some(sys),
        cpuset: if cpusets { Some(Vec::new()) } else { None },
        prio: Some(NORMAL_PRIORITY_CLASS),
        io: Some(IO_NORMAL),
        mem: Some(MEMORY_PRIORITY_NORMAL),
        eco: Eco::Default,
    }
}

fn long_name(a: &str) -> Option<String> {
    let n = match a {
        "-h" => "help",
        "-a" => "affinity",
        "-c" => "cores",
        "-p" => "priority",
        "-m" => "memory",
        "-e" => "eco",
        "-l" => "lowest",
        "-o" => "once",
        "-r" => "restore",
        "-i" => "interval",
        _ => return a.strip_prefix("--").map(|s| s.to_string()),
    };
    Some(n.to_string())
}

fn value(args: &[String], i: &mut usize, flag: &str) -> String {
    *i += 1;
    args.get(*i)
        .cloned()
        .unwrap_or_else(|| fail(&format!("{flag} needs a value")))
}

fn exe_dir_file(name: &str) -> PathBuf {
    env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join(name)))
        .unwrap_or_else(|| PathBuf::from(name))
}

fn default_config_path() -> PathBuf {
    exe_dir_file(CONFIG_NAME)
}

fn default_log_path() -> PathBuf {
    exe_dir_file(LOG_NAME)
}

/// Quotes one argument for a Windows command line (CreateProcess / Run key rules).
fn quote_arg(a: &str) -> String {
    if !a.is_empty() && !a.contains([' ', '\t', '"']) {
        return a.to_string();
    }
    let mut out = String::from("\"");
    let mut backslashes = 0usize;
    for c in a.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                out.push_str(&"\\".repeat(backslashes * 2 + 1));
                out.push('"');
                backslashes = 0;
            }
            _ => {
                out.push_str(&"\\".repeat(backslashes));
                backslashes = 0;
                out.push(c);
            }
        }
    }
    out.push_str(&"\\".repeat(backslashes * 2));
    out.push('"');
    out
}

fn fmt_code(c: u32) -> String {
    if c >= 0x8000_0000 {
        format!("0x{c:08X}")
    } else {
        c.to_string()
    }
}

fn fmt_ts(y: u16, mo: u16, d: u16, h: u16, mi: u16, s: u16) -> String {
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}")
}

// ---------- logging ----------

fn timestamp() -> String {
    unsafe {
        let mut st: SYSTEMTIME = zeroed();
        GetLocalTime(&mut st);
        fmt_ts(st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond)
    }
}

/// Starts logging to `path`. A log over 512 KB is moved to `<name>.old` first.
fn init_log(path: &Path) {
    if let Ok(md) = fs::metadata(path) {
        if md.len() > LOG_MAX_BYTES {
            let mut old = path.as_os_str().to_owned();
            old.push(".old");
            let _ = fs::rename(path, PathBuf::from(old));
        }
    }
    let _ = LOG_PATH.set(path.to_path_buf());
}

fn log_line(msg: &str) {
    if let Some(p) = LOG_PATH.get() {
        if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(p) {
            let _ = writeln!(f, "{} {}", timestamp(), msg);
        }
    }
}

// ---------- small Windows helpers ----------

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// True if another chrome-ecore is running (its stop event exists).
fn is_running() -> bool {
    unsafe {
        let name = wide(STOP_EVENT);
        let h = OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr());
        if h.is_null() {
            // Access denied means it exists but belongs to an elevated copy.
            GetLastError() == ERROR_ACCESS_DENIED
        } else {
            CloseHandle(h);
            true
        }
    }
}

/// Signals a running copy to stop. Err(code) if it could not be opened.
fn send_stop() -> Result<(), u32> {
    unsafe {
        let name = wide(STOP_EVENT);
        let h = OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr());
        if h.is_null() {
            return Err(GetLastError());
        }
        let ok = SetEvent(h);
        let err = GetLastError();
        CloseHandle(h);
        if ok == 0 {
            Err(err)
        } else {
            Ok(())
        }
    }
}

fn run_key_set(value: &str) -> Result<(), u32> {
    unsafe {
        let mut hkey: HKEY = null_mut();
        let sub = wide(RUN_KEY);
        let rc = RegCreateKeyExW(
            HKEY_CURRENT_USER,
            sub.as_ptr(),
            0,
            null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            null(),
            &mut hkey,
            null_mut(),
        );
        if rc != 0 {
            return Err(rc);
        }
        let name = wide(RUN_VALUE);
        let data = wide(value);
        let rc = RegSetValueExW(
            hkey,
            name.as_ptr(),
            0,
            REG_SZ,
            data.as_ptr() as *const u8,
            (data.len() * 2) as u32,
        );
        RegCloseKey(hkey);
        if rc != 0 {
            Err(rc)
        } else {
            Ok(())
        }
    }
}

/// Ok(true) if removed, Ok(false) if there was no entry.
fn run_key_delete() -> Result<bool, u32> {
    unsafe {
        let sub = wide(RUN_KEY);
        let name = wide(RUN_VALUE);
        let rc = RegDeleteKeyValueW(HKEY_CURRENT_USER, sub.as_ptr(), name.as_ptr());
        match rc {
            0 => Ok(true),
            2 => Ok(false), // ERROR_FILE_NOT_FOUND
            e => Err(e),
        }
    }
}

/// Starts this exe again with no console window, then returns.
fn spawn_background(args: &[String]) -> Result<(), u32> {
    let exe = env::current_exe().map_err(|_| 0u32)?;
    let mut cmd = quote_arg(&exe.display().to_string());
    for a in args {
        cmd.push(' ');
        cmd.push_str(&quote_arg(a));
    }
    cmd.push_str(" --background-child");
    let mut w = wide(&cmd);
    unsafe {
        let mut si: STARTUPINFOW = zeroed();
        si.cb = size_of::<STARTUPINFOW>() as u32;
        let mut pi: PROCESS_INFORMATION = zeroed();
        let ok = CreateProcessW(
            null(),
            w.as_mut_ptr(),
            null(),
            null(),
            0,
            DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP,
            null(),
            null(),
            &si,
            &mut pi,
        );
        if ok == 0 {
            return Err(GetLastError());
        }
        CloseHandle(pi.hThread);
        CloseHandle(pi.hProcess);
    }
    Ok(())
}

// ---------- CPU topology ----------

/// Parses the buffer filled by GetSystemCpuSetInformation. Only CPU Set records of group 0 are kept.
/// Record layout: Size @0, Type @4 (0 = CPU set), Id @8, Group @12 (u16),
/// LogicalProcessorIndex @14, EfficiencyClass @18.
fn parse_cpu_sets(bytes: &[u8]) -> Vec<Cpu> {
    let mut out = Vec::new();
    let mut off = 0usize;
    while off + 8 <= bytes.len() {
        let size = u32::from_le_bytes(bytes[off..off + 4].try_into().unwrap()) as usize;
        let typ = u32::from_le_bytes(bytes[off + 4..off + 8].try_into().unwrap());
        if size < 8 || off + size > bytes.len() {
            break;
        }
        if typ == 0 && size >= 24 {
            let id = u32::from_le_bytes(bytes[off + 8..off + 12].try_into().unwrap());
            let group = u16::from_le_bytes(bytes[off + 12..off + 14].try_into().unwrap());
            if group == 0 {
                out.push(Cpu {
                    id,
                    index: bytes[off + 14] as u32,
                    class: bytes[off + 18],
                });
            }
        }
        off += size;
    }
    out.sort_by_key(|c| c.index);
    out
}

fn cpu_topology() -> Vec<Cpu> {
    unsafe {
        let mut len: u32 = 0;
        GetSystemCpuSetInformation(null_mut(), 0, &mut len, GetCurrentProcess(), 0);
        if len == 0 {
            return Vec::new();
        }
        // u64 backing store keeps the buffer 8-byte aligned.
        let mut buf = vec![0u64; (len as usize + 7) / 8];
        if GetSystemCpuSetInformation(buf.as_mut_ptr() as *mut _, len, &mut len, GetCurrentProcess(), 0)
            == 0
        {
            return Vec::new();
        }
        let bytes = std::slice::from_raw_parts(buf.as_ptr() as *const u8, len as usize);
        parse_cpu_sets(bytes)
    }
}

/// Mask of the lowest-efficiency-class CPUs. None if the CPU is not hybrid.
fn auto_e_mask(topo: &[Cpu]) -> Option<usize> {
    let min = topo.iter().map(|c| c.class).min()?;
    let max = topo.iter().map(|c| c.class).max()?;
    if min == max {
        return None;
    }
    let mut mask = 0usize;
    for c in topo {
        if c.class == min && c.index < usize::BITS {
            mask |= 1usize << c.index;
        }
    }
    Some(mask)
}

/// Sorted CPU Set ids of the CPUs in `mask`.
fn mask_to_ids(mask: usize, topo: &[Cpu]) -> Vec<u32> {
    let mut ids: Vec<u32> = topo
        .iter()
        .filter(|c| c.index < usize::BITS && mask & (1usize << c.index) != 0)
        .map(|c| c.id)
        .collect();
    ids.sort_unstable();
    ids
}

fn fmt_cores(mask: usize) -> String {
    (0..usize::BITS)
        .filter(|i| mask & (1usize << i) != 0)
        .map(|i| i.to_string())
        .collect::<Vec<_>>()
        .join(",")
}

fn system_affinity_mask() -> usize {
    unsafe {
        let (mut p, mut s) = (0usize, 0usize);
        GetProcessAffinityMask(GetCurrentProcess(), &mut p, &mut s);
        s
    }
}

// ---------- process handling ----------

fn chrome_pids() -> Vec<u32> {
    let mut pids = Vec::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return pids;
        }
        let mut entry: PROCESSENTRY32W = zeroed();
        entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        if Process32FirstW(snap, &mut entry) != 0 {
            loop {
                let n = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                let name = String::from_utf16_lossy(&entry.szExeFile[..n]);
                if name.eq_ignore_ascii_case(TARGET) {
                    pids.push(entry.th32ProcessID);
                }
                if Process32NextW(snap, &mut entry) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snap);
    }
    pids
}

/// Process id that owns the window in front, if any.
fn foreground_pid() -> Option<u32> {
    unsafe {
        let w = GetForegroundWindow();
        if w.is_null() {
            return None;
        }
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(w, &mut pid);
        if pid == 0 {
            None
        } else {
            Some(pid)
        }
    }
}

/// System-wide RAM use in percent.
fn ram_load_percent() -> Option<u32> {
    unsafe {
        let mut m: MEMORYSTATUSEX = zeroed();
        m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
        if GlobalMemoryStatusEx(&mut m) != 0 {
            Some(m.dwMemoryLoad)
        } else {
            None
        }
    }
}

/// Returns (ControlMask, StateMask) of the process's power throttling policy.
unsafe fn eco_get(h: HANDLE) -> Option<(u32, u32)> {
    let mut st = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: 0,
        StateMask: 0,
    };
    let ok = GetProcessInformation(
        h,
        ProcessPowerThrottling,
        &mut st as *mut PROCESS_POWER_THROTTLING_STATE as *mut c_void,
        size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
    );
    if ok != 0 {
        Some((st.ControlMask, st.StateMask))
    } else {
        None
    }
}

unsafe fn eco_set(h: HANDLE, control: u32, state: u32) -> bool {
    let st = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: control,
        StateMask: state,
    };
    SetProcessInformation(
        h,
        ProcessPowerThrottling,
        &st as *const PROCESS_POWER_THROTTLING_STATE as *const c_void,
        size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
    ) != 0
}

unsafe fn mem_get(h: HANDLE) -> Option<u32> {
    let mut mi = MEMORY_PRIORITY_INFORMATION { MemoryPriority: 0 };
    let ok = GetProcessInformation(
        h,
        ProcessMemoryPriority,
        &mut mi as *mut MEMORY_PRIORITY_INFORMATION as *mut c_void,
        size_of::<MEMORY_PRIORITY_INFORMATION>() as u32,
    );
    if ok != 0 {
        Some(mi.MemoryPriority)
    } else {
        None
    }
}

unsafe fn mem_set(h: HANDLE, level: u32) -> bool {
    let mi = MEMORY_PRIORITY_INFORMATION {
        MemoryPriority: level,
    };
    SetProcessInformation(
        h,
        ProcessMemoryPriority,
        &mi as *const MEMORY_PRIORITY_INFORMATION as *const c_void,
        size_of::<MEMORY_PRIORITY_INFORMATION>() as u32,
    ) != 0
}

type NtQueryFn = unsafe extern "system" fn(HANDLE, i32, *mut c_void, u32, *mut u32) -> i32;
type NtSetFn = unsafe extern "system" fn(HANDLE, i32, *const c_void, u32) -> i32;

/// NTSTATUS used when ntdll functions cannot be found.
const STATUS_NOT_FOUND: u32 = 0xC000_0225;

/// Loads NtQueryInformationProcess / NtSetInformationProcess from ntdll.dll (always loaded).
fn nt_fns() -> Option<(NtQueryFn, NtSetFn)> {
    static FNS: OnceLock<Option<(NtQueryFn, NtSetFn)>> = OnceLock::new();
    *FNS.get_or_init(|| unsafe {
        let dll = wide("ntdll.dll");
        let m = GetModuleHandleW(dll.as_ptr());
        if m.is_null() {
            return None;
        }
        let q = GetProcAddress(m, b"NtQueryInformationProcess\0".as_ptr())?;
        let s = GetProcAddress(m, b"NtSetInformationProcess\0".as_ptr())?;
        Some((
            std::mem::transmute::<unsafe extern "system" fn() -> isize, NtQueryFn>(q),
            std::mem::transmute::<unsafe extern "system" fn() -> isize, NtSetFn>(s),
        ))
    })
}

/// I/O priority goes through the NT call that Process Lasso and Process Hacker use.
unsafe fn io_get(h: HANDLE) -> Option<u32> {
    let (query, _) = nt_fns()?;
    let mut v: u32 = 0;
    let mut ret: u32 = 0;
    let st = query(
        h,
        PROCESS_IO_PRIORITY,
        &mut v as *mut u32 as *mut c_void,
        size_of::<u32>() as u32,
        &mut ret,
    );
    if st >= 0 {
        Some(v)
    } else {
        None
    }
}

/// Err carries the NTSTATUS as a number.
unsafe fn io_set(h: HANDLE, level: u32) -> Result<(), u32> {
    let (_, set) = match nt_fns() {
        Some(f) => f,
        None => return Err(STATUS_NOT_FOUND),
    };
    let v: u32 = level;
    let st = set(
        h,
        PROCESS_IO_PRIORITY,
        &v as *const u32 as *const c_void,
        size_of::<u32>() as u32,
    );
    if st >= 0 {
        Ok(())
    } else {
        Err(st as u32)
    }
}

/// Current default CPU Sets of the process (sorted). Empty = none assigned.
unsafe fn cpuset_get(h: HANDLE) -> Option<Vec<u32>> {
    let mut req: u32 = 0;
    if GetProcessDefaultCpuSets(h, null_mut(), 0, &mut req) != 0 {
        return Some(Vec::new());
    }
    if req == 0 {
        return None;
    }
    let mut v = vec![0u32; req as usize];
    let mut req2: u32 = 0;
    if GetProcessDefaultCpuSets(h, v.as_mut_ptr(), req, &mut req2) != 0 {
        v.truncate(req2 as usize);
        v.sort_unstable();
        Some(v)
    } else {
        None
    }
}

unsafe fn cpuset_set(h: HANDLE, ids: &[u32]) -> bool {
    let ptr = if ids.is_empty() { null() } else { ids.as_ptr() };
    SetProcessDefaultCpuSets(h, ptr, ids.len() as u32) != 0
}

/// Names of the settings that failed and their error codes. Empty = everything applied.
type Fails = Vec<(&'static str, u32)>;

/// The process exited between the snapshot and OpenProcess.
fn is_gone(f: &Fails) -> bool {
    f.len() == 1 && f[0] == ("open", ERROR_INVALID_PARAMETER)
}

fn describe_fails(f: &Fails) -> String {
    let mut s = f
        .iter()
        .map(|(n, c)| format!("{n} (error {})", fmt_code(*c)))
        .collect::<Vec<_>>()
        .join(", ");
    if f.iter().any(|&(_, c)| c == ERROR_ACCESS_DENIED) {
        s.push_str("; access denied: run as Administrator if Chrome is elevated");
    }
    s
}

/// Applies every setting only when the current value differs, so Chrome changing
/// something back gets corrected on the next scan.
fn apply(pid: u32, p: &Profile) -> Fails {
    let mut fails: Fails = Vec::new();
    unsafe {
        let h = OpenProcess(
            PROCESS_SET_INFORMATION | PROCESS_SET_LIMITED_INFORMATION | PROCESS_QUERY_LIMITED_INFORMATION,
            0,
            pid,
        );
        if h.is_null() {
            fails.push(("open", GetLastError()));
            return fails;
        }

        // Hard CPU affinity
        if let Some(mask) = p.affinity {
            let (mut pm, mut sm) = (0usize, 0usize);
            if (GetProcessAffinityMask(h, &mut pm, &mut sm) == 0 || pm != mask)
                && SetProcessAffinityMask(h, mask) == 0
            {
                fails.push(("affinity", GetLastError()));
            }
        }

        // Soft CPU Sets
        if let Some(ids) = &p.cpuset {
            if cpuset_get(h).as_deref() != Some(ids.as_slice()) && !cpuset_set(h, ids) {
                fails.push(("cpu-sets", GetLastError()));
            }
        }

        // Priority class
        if let Some(pr) = p.prio {
            if GetPriorityClass(h) != pr && SetPriorityClass(h, pr) == 0 {
                fails.push(("priority", GetLastError()));
            }
        }

        // I/O priority
        if let Some(io) = p.io {
            if io_get(h) != Some(io) {
                if let Err(e) = io_set(h, io) {
                    fails.push(("io-priority", e));
                }
            }
        }

        // Efficiency mode (EcoQoS); other policy bits Chrome may have set are preserved.
        match p.eco {
            Eco::Keep => {}
            Eco::On => {
                let cur = eco_get(h);
                let (c, s) = cur.unwrap_or((0, 0));
                let already = cur.is_some() && c & EXEC != 0 && s & EXEC != 0;
                if !already && !eco_set(h, c | EXEC, s | EXEC) {
                    fails.push(("efficiency-mode", GetLastError()));
                }
            }
            Eco::Default => {
                let cur = eco_get(h);
                let (c, s) = cur.unwrap_or((0, 0));
                let already = cur.is_some() && c & EXEC == 0;
                if !already && !eco_set(h, c & !EXEC, s & !EXEC) {
                    fails.push(("efficiency-mode", GetLastError()));
                }
            }
        }

        // Memory priority
        if let Some(m) = p.mem {
            if mem_get(h) != Some(m) && !mem_set(h, m) {
                fails.push(("memory-priority", GetLastError()));
            }
        }

        CloseHandle(h);
    }
    fails
}

/// Applies `p` to every pid. Reports each new pid once (console) and every failure (console + log).
/// Returns (ok, failed).
fn pass(p: &Profile, pids: &[u32], seen: &mut HashSet<u32>, announce: bool) -> (usize, usize) {
    let (mut ok, mut bad) = (0usize, 0usize);
    for &pid in pids {
        let f = apply(pid, p);
        if is_gone(&f) {
            continue;
        }
        if f.is_empty() {
            ok += 1;
        } else {
            bad += 1;
        }
        if seen.insert(pid) && announce {
            if f.is_empty() {
                say!("pid {pid}: applied");
            } else {
                warn_!("pid {pid}: failed: {}", describe_fails(&f));
            }
        }
    }
    seen.retain(|x| pids.contains(x));
    (ok, bad)
}

/// Empties the working set of every listed Chrome process using at least `min_bytes` of RAM.
/// Returns (trimmed, failed).
fn trim_pass(pids: &[u32], min_bytes: usize) -> (usize, usize) {
    let (mut trimmed, mut failed) = (0usize, 0usize);
    for &pid in pids {
        unsafe {
            let h = OpenProcess(
                PROCESS_QUERY_INFORMATION | PROCESS_SET_QUOTA | PROCESS_VM_READ,
                0,
                pid,
            );
            if h.is_null() {
                if GetLastError() != ERROR_INVALID_PARAMETER {
                    failed += 1;
                }
                continue;
            }
            let mut pmc: PROCESS_MEMORY_COUNTERS = zeroed();
            pmc.cb = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
            if K32GetProcessMemoryInfo(h, &mut pmc, pmc.cb) != 0 && pmc.WorkingSetSize >= min_bytes {
                if K32EmptyWorkingSet(h) != 0 {
                    trimmed += 1;
                } else {
                    failed += 1;
                }
            }
            CloseHandle(h);
        }
    }
    (trimmed, failed)
}

/// Puts this program itself at below-normal priority in Efficiency mode.
fn lower_self() {
    unsafe {
        let me = GetCurrentProcess();
        SetPriorityClass(me, BELOW_NORMAL_PRIORITY_CLASS);
        eco_set(me, EXEC, EXEC);
    }
}

// ---------- running ----------

unsafe extern "system" fn ctrl_handler(kind: u32) -> BOOL {
    STOP.store(true, Ordering::SeqCst);
    let h = STOP_EVT.load(Ordering::SeqCst);
    if h != 0 {
        SetEvent(h as HANDLE);
    }
    // Closing the window / logoff / shutdown: give the main loop time to undo the settings.
    if kind == CTRL_CLOSE_EVENT || kind == CTRL_LOGOFF_EVENT || kind == CTRL_SHUTDOWN_EVENT {
        for _ in 0..40 {
            if DONE.load(Ordering::SeqCst) {
                break;
            }
            sleep(Duration::from_millis(100));
        }
    }
    1
}

fn banner_text(rt: &Runtime) -> String {
    let mut s = format!(
        "target: {TARGET} | mode: {} | cpus {} (0x{:X}) | priority: {} | io: {} | memory: {} | eco: {}",
        mode_label(rt.mode),
        fmt_cores(rt.mask),
        rt.mask,
        prio_label(rt.profile.prio),
        io_label(rt.profile.io),
        mem_label(rt.profile.mem),
        if rt.profile.eco == Eco::On { "on" } else { "keep" },
    );
    match &rt.boost {
        Some(b) => {
            let cores = match (&b.affinity, &b.cpuset) {
                (Some(m), _) => fmt_cores(*m),
                (None, Some(ids)) if ids.is_empty() => "all".to_string(),
                _ => "set by CPU Sets".to_string(),
            };
            s += &format!(
                " | boost: on (cpus {cores}, priority {})",
                prio_label(b.prio)
            );
        }
        None => s += " | boost: off",
    }
    s += &match rt.trim_bytes {
        Some(b) => format!(
            " | trim: {} MB every {} s{}",
            b / (1024 * 1024),
            rt.trim_every,
            if rt.trim_ram > 0 {
                format!(" when RAM >= {}%", rt.trim_ram)
            } else {
                String::new()
            }
        ),
        None => " | trim: off".to_string(),
    };
    s += &format!(" | scan: {} ms", rt.interval_ms);
    if let Some(l) = &rt.log {
        s += &format!(" | log: {}", l.display());
    }
    s
}

struct LoopState {
    seen: HashSet<u32>,
    last_trim: Instant,
    last_focus: Option<bool>,
    trim_warned: bool,
}

/// Chooses the profile for this scan. Returns it and whether a Chrome window is in front.
fn pick<'a>(rt: &'a Runtime, pids: &[u32]) -> (&'a Profile, bool) {
    let focused = foreground_pid().map_or(false, |p| pids.contains(&p));
    match (&rt.boost, focused) {
        (Some(b), true) => (b, true),
        _ => (&rt.profile, focused),
    }
}

/// One scan of the running Chrome processes.
fn scan(rt: &Runtime, st: &mut LoopState) {
    let pids = chrome_pids();
    let (profile, focused) = pick(rt, &pids);
    if rt.boost.is_some() && st.last_focus != Some(focused) {
        note!(
            "{}",
            if focused {
                "Chrome is in front: boost profile"
            } else {
                "Chrome is in the background: normal profile"
            }
        );
        st.last_focus = Some(focused);
    }
    pass(profile, &pids, &mut st.seen, true);

    if let Some(min) = rt.trim_bytes {
        if st.last_trim.elapsed() >= Duration::from_secs(rt.trim_every) {
            st.last_trim = Instant::now();
            let ram_ok = rt.trim_ram == 0 || ram_load_percent().map_or(true, |l| l >= rt.trim_ram);
            if !focused && ram_ok {
                let (t, f) = trim_pass(&pids, min);
                if t > 0 {
                    note!(
                        "trimmed {t} process(es){}",
                        if f > 0 { format!(", {f} failed") } else { String::new() }
                    );
                } else if f > 0 && !st.trim_warned {
                    st.trim_warned = true;
                    warn_!("trim: could not trim {f} process(es)");
                }
            }
        }
    }
}

fn run(rt: &Runtime) {
    unsafe {
        let mname = wide(MUTEX_NAME);
        SetLastError(0);
        let mutex = CreateMutexW(null(), 0, mname.as_ptr());
        if mutex.is_null() {
            let e = GetLastError();
            if e == ERROR_ACCESS_DENIED {
                fail("chrome-ecore is already running as Administrator (stop it with --stop from an Administrator window)");
            }
            fail(&format!("cannot create the instance lock (error {e})"));
        }
        if GetLastError() == ERROR_ALREADY_EXISTS {
            fail("chrome-ecore is already running (stop it with --stop)");
        }
        let ename = wide(STOP_EVENT);
        let evt = CreateEventW(null(), 1, 0, ename.as_ptr());
        if evt.is_null() {
            fail(&format!("cannot create the stop event (error {})", GetLastError()));
        }
        STOP_EVT.store(evt as usize, Ordering::SeqCst);
        SetConsoleCtrlHandler(Some(ctrl_handler), 1);

        if let Some(p) = &rt.log {
            init_log(p);
        }
        lower_self();
        note!("start | {}", banner_text(rt));
        say!("running; Ctrl+C or --stop to stop");

        let mut st = LoopState {
            seen: HashSet::new(),
            last_trim: Instant::now(),
            last_focus: None,
            trim_warned: false,
        };
        loop {
            if STOP.load(Ordering::SeqCst) {
                break;
            }
            // A bug in one scan must not kill the background copy.
            if catch_unwind(AssertUnwindSafe(|| scan(rt, &mut st))).is_err() {
                warn_!("internal error during a scan; continuing");
            }
            if WaitForSingleObject(evt, rt.interval_ms as u32) == WAIT_OBJECT_0 {
                break;
            }
        }

        if !rt.keep_on_exit {
            let pids = chrome_pids();
            let (ok, _) = pass(
                &restore_profile(system_affinity_mask(), rt.mode != Mode::Affinity),
                &pids,
                &mut HashSet::new(),
                false,
            );
            note!("stopped; restored {ok} Chrome process(es) to defaults");
        } else {
            note!("stopped; settings left in place");
        }
        DONE.store(true, Ordering::SeqCst);
        CloseHandle(evt);
        CloseHandle(mutex);
    }
}

// ---------- main ----------

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();

    // Pass 1: where is the config file, and is this the hidden background copy?
    let mut config_path: Option<PathBuf> = None;
    let mut no_config = false;
    let mut child = false;
    let mut k = 0;
    while k < args.len() {
        match args[k].as_str() {
            "--config" => {
                k += 1;
                let v = args
                    .get(k)
                    .unwrap_or_else(|| fail("--config needs a path"));
                config_path = Some(PathBuf::from(v));
            }
            "--no-config" => no_config = true,
            "--background-child" => child = true,
            _ => {}
        }
        k += 1;
    }
    if child {
        QUIET.store(true, Ordering::Relaxed);
    }

    // Config file first, then the command line on top of it.
    let explicit = config_path.is_some();
    let cfg_path = config_path.unwrap_or_else(default_config_path);
    let mut s = Settings::default();
    let mut config_found = false;
    if !no_config {
        match fs::read_to_string(&cfg_path) {
            Ok(text) => {
                config_found = true;
                load_ini(&mut s, &text)
                    .unwrap_or_else(|e| fail(&format!("{}: {e}", cfg_path.display())));
            }
            Err(e) => {
                if explicit || e.kind() != std::io::ErrorKind::NotFound {
                    fail(&format!("cannot read {}: {e}", cfg_path.display()));
                }
            }
        }
    }

    // Pass 2: the command line.
    let mut action = Action::Run;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].clone();
        let name = match long_name(&a) {
            Some(n) => n,
            None => fail(&format!("unknown option '{a}' (see --help)")),
        };
        match name.as_str() {
            "help" => {
                print!("{HELP}");
                return;
            }
            "info" => action = Action::Info,
            "once" => action = Action::Once,
            "restore" => action = Action::Restore,
            "stop" => action = Action::Stop,
            "install" => action = Action::Install,
            "uninstall" => action = Action::Uninstall,
            "write-config" => action = Action::WriteConfig,
            "config" => {
                i += 1; // value already read in pass 1
            }
            "no-config" | "background-child" => {}
            n if VALUE_OPTS.contains(&n) => {
                let v = value(&args, &mut i, &a);
                set_opt(&mut s, n, Some(&v)).unwrap_or_else(|e| fail(&e));
            }
            n => match n.strip_prefix("no-") {
                Some(b) if BOOL_OPTS.contains(&b) => {
                    set_opt(&mut s, b, Some("off")).unwrap_or_else(|e| fail(&e));
                }
                _ => set_opt(&mut s, n, None).unwrap_or_else(|e| fail(&e)),
            },
        }
        i += 1;
    }

    let topo = cpu_topology();
    let sys = system_affinity_mask();

    // Actions that need no resolved settings.
    match action {
        Action::Info => {
            for c in &topo {
                println!(
                    "cpu {}: CPU Set id {}, efficiency class {}",
                    c.index, c.id, c.class
                );
            }
            match auto_e_mask(&topo) {
                Some(m) => println!("E-core mask: 0x{m:X} (cpus {})", fmt_cores(m)),
                None => println!("No E-cores detected (CPU is not hybrid)."),
            }
            println!("running: {}", if is_running() { "yes" } else { "no" });
            println!(
                "config: {} ({})",
                cfg_path.display(),
                if no_config {
                    "ignored"
                } else if config_found {
                    "loaded"
                } else {
                    "not found"
                }
            );
            return;
        }
        Action::Stop => {
            match send_stop() {
                Err(e) if e == ERROR_FILE_NOT_FOUND => {
                    println!("chrome-ecore is not running.");
                }
                Err(e) => fail(&format!(
                    "could not signal the running copy (error {e}); if it runs as Administrator, run this as Administrator too"
                )),
                Ok(()) => {
                    for _ in 0..30 {
                        if !is_running() {
                            println!("stopped.");
                            return;
                        }
                        sleep(Duration::from_millis(100));
                    }
                    println!("stop signal sent.");
                }
            }
            return;
        }
        Action::Uninstall => {
            match run_key_delete() {
                Ok(true) => println!("start-at-login entry removed. (A running copy keeps running; use --stop.)"),
                Ok(false) => println!("there was no start-at-login entry."),
                Err(e) => fail(&format!("could not remove the entry (error {e})")),
            }
            return;
        }
        Action::Restore => {
            let pids = chrome_pids();
            let (ok, bad) = pass(&restore_profile(sys, true), &pids, &mut HashSet::new(), false);
            if ok + bad == 0 {
                println!("chrome.exe is not running; nothing to restore.");
            } else {
                println!(
                    "restored {ok} process(es) to all CPUs (0x{sys:X}), normal priority, normal I/O, default power, normal memory priority; {bad} failed."
                );
                if is_running() {
                    println!("chrome-ecore is still running and will re-apply; stop it with --stop.");
                }
            }
            return;
        }
        _ => {}
    }

    // Everything below needs valid settings; report problems in the visible window.
    let rt = resolve(&s, &topo, sys).unwrap_or_else(|e| fail(&e));

    match action {
        Action::WriteConfig | Action::Install => {
            if let Err(e) = fs::write(&cfg_path, to_ini(&s)) {
                fail(&format!("cannot write {}: {e}", cfg_path.display()));
            }
            println!("settings saved to {}", cfg_path.display());
            if action == Action::Install {
                let exe = env::current_exe()
                    .unwrap_or_else(|e| fail(&format!("cannot find this exe: {e}")));
                let mut cmd = quote_arg(&exe.display().to_string());
                if cfg_path != default_config_path() {
                    cmd.push_str(" --config ");
                    cmd.push_str(&quote_arg(&cfg_path.display().to_string()));
                }
                cmd.push_str(" --hide");
                match run_key_set(&cmd) {
                    Ok(()) => println!(
                        "will start hidden at login: {cmd}\nKeep the exe and the .ini where they are. Start it now with: chrome-ecore.exe --hide\nIt writes chrome-ecore.log next to the exe."
                    ),
                    Err(e) => fail(&format!("could not write the start-at-login entry (error {e})")),
                }
            }
        }
        Action::Once => {
            let pids = chrome_pids();
            let (profile, _) = pick(&rt, &pids);
            let (ok, bad) = pass(profile, &pids, &mut HashSet::new(), true);
            if ok + bad == 0 {
                println!("chrome.exe is not running; nothing applied.");
            } else {
                println!("done: {ok} applied, {bad} failed.");
            }
        }
        Action::Run => {
            if rt.hide && !child {
                if is_running() {
                    fail("chrome-ecore is already running (stop it with --stop)");
                }
                if let Err(e) = spawn_background(&args) {
                    fail(&format!("could not start the background copy (error {e})"));
                }
                for _ in 0..30 {
                    if is_running() {
                        println!("{}", banner_text(&rt));
                        println!("running hidden in the background. Stop it with: chrome-ecore.exe --stop");
                        return;
                    }
                    sleep(Duration::from_millis(100));
                }
                println!("started, but could not confirm it is running. Run without --hide to see errors.");
            } else {
                run(&rt);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SYS: usize = 0xFF;

    /// i3-1215U style: 2 P-cores with HT (cpus 0-3, class 1) + 4 E-cores (cpus 4-7, class 0).
    fn topo_i3() -> Vec<Cpu> {
        (0..8u32)
            .map(|i| Cpu {
                id: 256 + i,
                index: i,
                class: if i < 4 { 1 } else { 0 },
            })
            .collect()
    }

    fn rec(typ: u32, id: u32, group: u16, idx: u8, class: u8) -> Vec<u8> {
        let mut b = vec![0u8; 32];
        b[0..4].copy_from_slice(&32u32.to_le_bytes());
        b[4..8].copy_from_slice(&typ.to_le_bytes());
        b[8..12].copy_from_slice(&id.to_le_bytes());
        b[12..14].copy_from_slice(&group.to_le_bytes());
        b[14] = idx;
        b[18] = class;
        b
    }

    #[test]
    fn mask_parsing() {
        assert_eq!(parse_mask("0xF0"), Ok(0xF0));
        assert_eq!(parse_mask("0Xf0"), Ok(0xF0));
        assert_eq!(parse_mask("240"), Ok(240));
        assert!(parse_mask("zz").is_err());
    }

    #[test]
    fn core_list_parsing() {
        assert_eq!(parse_cores("4-7"), Ok(0xF0));
        assert_eq!(parse_cores("4,5,6,7"), Ok(0xF0));
        assert_eq!(parse_cores("4-5"), Ok(0x30));
        assert_eq!(parse_cores("0,2-3"), Ok(0b1101));
        assert!(parse_cores("7-4").is_err());
        assert!(parse_cores("").is_err());
        assert!(parse_cores("99").is_err());
        assert!(parse_cores("a").is_err());
    }

    #[test]
    fn level_parsing() {
        assert_eq!(parse_priority("low"), Ok(Some(IDLE_PRIORITY_CLASS)));
        assert_eq!(parse_priority("IDLE"), Ok(Some(IDLE_PRIORITY_CLASS)));
        assert_eq!(parse_priority("keep"), Ok(None));
        assert!(parse_priority("realtime").is_err());
        assert_eq!(parse_memory("very-low"), Ok(Some(MEMORY_PRIORITY_VERY_LOW)));
        assert_eq!(parse_memory("keep"), Ok(None));
        assert!(parse_memory("zero").is_err());
        assert_eq!(parse_io("very-low"), Ok(Some(0)));
        assert_eq!(parse_io("low"), Ok(Some(1)));
        assert_eq!(parse_io("normal"), Ok(Some(2)));
        assert!(parse_io("high").is_err());
        assert_eq!(parse_mode("soft"), Ok(Mode::CpuSet));
        assert_eq!(parse_mode("CPUSET"), Ok(Mode::CpuSet));
        assert_eq!(parse_mode("hard"), Ok(Mode::Affinity));
        assert_eq!(parse_mode("both"), Ok(Mode::Both));
        assert!(parse_mode("x").is_err());
        assert_eq!(prio_label(Some(IDLE_PRIORITY_CLASS)), "idle");
        assert_eq!(mem_label(Some(MEMORY_PRIORITY_VERY_LOW)), "very-low");
        assert_eq!(io_label(Some(IO_VERY_LOW)), "very-low");
    }

    #[test]
    fn e_core_mask_detection() {
        assert_eq!(auto_e_mask(&topo_i3()), Some(0xF0));
        let flat: Vec<Cpu> = (0..8u32)
            .map(|i| Cpu { id: 256 + i, index: i, class: 0 })
            .collect();
        assert_eq!(auto_e_mask(&flat), None);
        assert_eq!(auto_e_mask(&[]), None);
        assert_eq!(fmt_cores(0xF0), "4,5,6,7");
    }

    #[test]
    fn cpu_set_buffer_parsing() {
        let mut buf = Vec::new();
        for i in 0..8u8 {
            buf.extend(rec(0, 256 + i as u32, 0, i, if i < 4 { 1 } else { 0 }));
        }
        buf.extend(rec(0, 999, 1, 0, 0)); // other processor group: ignored
        buf.extend(rec(1, 777, 0, 0, 0)); // not a CPU set record: ignored
        let cpus = parse_cpu_sets(&buf);
        assert_eq!(cpus, topo_i3());

        // truncated buffer must not panic or read past the end
        let cut = &buf[..buf.len() - 5];
        let _ = parse_cpu_sets(cut);
        assert_eq!(parse_cpu_sets(&buf[..40]).len(), 1);
        // a zero-size record stops parsing
        let mut bad = rec(0, 1, 0, 0, 0);
        bad[0..4].copy_from_slice(&0u32.to_le_bytes());
        assert!(parse_cpu_sets(&bad).is_empty());
        assert!(parse_cpu_sets(&[]).is_empty());
    }

    #[test]
    fn mask_to_cpu_set_ids() {
        assert_eq!(mask_to_ids(0xF0, &topo_i3()), vec![260, 261, 262, 263]);
        assert_eq!(mask_to_ids(0x01, &topo_i3()), vec![256]);
        assert!(mask_to_ids(0xF0, &[]).is_empty());
    }

    #[test]
    fn comments_and_ini_loading() {
        assert_eq!(strip_comment("4-7   # E-cores"), "4-7  ");
        assert_eq!(strip_comment("C:\\a#b\\x.log"), "C:\\a#b\\x.log");
        let mut s = Settings::default();
        let text = "\u{feff}# comment\r\ncores = 4-7   # E-cores\r\n\r\npriority=idle\r\neco = true\r\nhide = off\r\ntrim = 300\r\n; other comment\r\nlog = C:\\Tools\\a b\\c.log\r\n";
        load_ini(&mut s, text).unwrap();
        assert_eq!(s.affinity, Some(0xF0));
        assert_eq!(s.prio, Some(Some(IDLE_PRIORITY_CLASS)));
        assert!(s.eco);
        assert!(!s.hide);
        assert_eq!(s.trim_mb, Some(300));
        assert_eq!(s.log.as_deref(), Some("C:\\Tools\\a b\\c.log"));

        let mut bad = Settings::default();
        assert!(load_ini(&mut bad, "nonsense").is_err());
        assert!(load_ini(&mut bad, "bogus = 1").is_err());
        assert!(load_ini(&mut bad, "priority = realtime").is_err());
        assert!(load_ini(&mut bad, "log = ").is_err());
    }

    #[test]
    fn ini_round_trip() {
        let mut s = Settings::default();
        s.affinity = Some(0xF0);
        s.mode = Some(Mode::Both);
        s.prio = Some(Some(IDLE_PRIORITY_CLASS));
        s.io = Some(Some(IO_VERY_LOW));
        s.mem = Some(None);
        s.eco = true;
        s.lowest = true;
        s.boost = true;
        s.boost_cores = Some(0x0F);
        s.boost_prio = Some(Some(ABOVE_NORMAL_PRIORITY_CLASS));
        s.hide = true;
        s.keep_on_exit = true;
        s.trim_mb = Some(0);
        s.trim_every = Some(45);
        s.trim_ram = Some(70);
        s.interval_ms = Some(750);
        s.log = Some("C:\\Tools\\a b\\c.log".to_string());
        let mut back = Settings::default();
        load_ini(&mut back, &to_ini(&s)).unwrap();
        assert_eq!(s, back);
    }

    #[test]
    fn bool_flags() {
        let mut s = Settings::default();
        set_opt(&mut s, "eco", None).unwrap();
        assert!(s.eco);
        set_opt(&mut s, "eco", Some("off")).unwrap();
        assert!(!s.eco);
        set_opt(&mut s, "boost", None).unwrap();
        assert!(s.boost);
        assert!(set_opt(&mut s, "eco", Some("maybe")).is_err());
        assert!(set_opt(&mut s, "cores", None).is_err());
        assert!(set_opt(&mut s, "nope", None).is_err());
    }

    #[test]
    fn lowest_preset_and_overrides() {
        let topo = topo_i3();
        let mut s = Settings::default();
        s.lowest = true;
        let rt = resolve(&s, &topo, SYS).unwrap();
        assert_eq!(rt.mask, 0xF0);
        assert_eq!(rt.profile.affinity, Some(0xF0));
        assert_eq!(rt.profile.cpuset, None);
        assert_eq!(rt.profile.prio, Some(IDLE_PRIORITY_CLASS));
        assert_eq!(rt.profile.io, Some(IO_VERY_LOW));
        assert_eq!(rt.profile.mem, Some(MEMORY_PRIORITY_VERY_LOW));
        assert_eq!(rt.profile.eco, Eco::On);
        assert!(rt.boost.is_none());

        // explicit settings win over the preset
        s.prio = Some(Some(BELOW_NORMAL_PRIORITY_CLASS));
        s.mem = Some(None);
        s.affinity = Some(0x30);
        let rt = resolve(&s, &topo, SYS).unwrap();
        assert_eq!(rt.profile.affinity, Some(0x30));
        assert_eq!(rt.profile.prio, Some(BELOW_NORMAL_PRIORITY_CLASS));
        assert_eq!(rt.profile.mem, None);
        assert_eq!(rt.profile.io, Some(IO_VERY_LOW));

        // no preset: nothing forced except affinity
        let rt = resolve(&Settings::default(), &topo, SYS).unwrap();
        assert_eq!(rt.profile.prio, None);
        assert_eq!(rt.profile.io, None);
        assert_eq!(rt.profile.mem, None);
        assert_eq!(rt.profile.eco, Eco::Keep);
        assert_eq!(rt.interval_ms, 500);
        assert_eq!(rt.trim_bytes, None);
    }

    #[test]
    fn profiles_by_mode() {
        let topo = topo_i3();
        let lv = Levels { prio: None, io: None, mem: None, eco: Eco::Keep };
        let p = make_profile(0xF0, Mode::Affinity, &topo, SYS, lv).unwrap();
        assert_eq!((p.affinity, p.cpuset.clone()), (Some(0xF0), None));
        let p = make_profile(0xF0, Mode::CpuSet, &topo, SYS, lv).unwrap();
        assert_eq!((p.affinity, p.cpuset.clone()), (None, Some(vec![260, 261, 262, 263])));
        let p = make_profile(0xF0, Mode::Both, &topo, SYS, lv).unwrap();
        assert_eq!((p.affinity, p.cpuset.clone()), (Some(0xF0), Some(vec![260, 261, 262, 263])));
        // all CPUs: CPU Sets are cleared, not listed
        let p = make_profile(SYS, Mode::CpuSet, &topo, SYS, lv).unwrap();
        assert_eq!(p.cpuset, Some(Vec::new()));
        // cannot map CPUs to sets without topology
        assert!(make_profile(0xF0, Mode::CpuSet, &[], SYS, lv).is_err());
        assert!(make_profile(0xF0, Mode::Affinity, &[], SYS, lv).is_ok());
    }

    #[test]
    fn boost_profile() {
        let topo = topo_i3();
        let mut s = Settings::default();
        s.lowest = true;
        s.boost = true;
        let rt = resolve(&s, &topo, SYS).unwrap();
        let b = rt.boost.unwrap();
        assert_eq!(b.affinity, Some(SYS));
        assert_eq!(b.prio, Some(NORMAL_PRIORITY_CLASS));
        assert_eq!(b.io, Some(IO_NORMAL));
        assert_eq!(b.mem, Some(MEMORY_PRIORITY_NORMAL));
        assert_eq!(b.eco, Eco::Default);

        s.boost_cores = Some(0x0F);
        s.boost_prio = Some(Some(ABOVE_NORMAL_PRIORITY_CLASS));
        let b = resolve(&s, &topo, SYS).unwrap().boost.unwrap();
        assert_eq!(b.affinity, Some(0x0F));
        assert_eq!(b.prio, Some(ABOVE_NORMAL_PRIORITY_CLASS));

        s.boost_cores = Some(0x1F00);
        assert!(resolve(&s, &topo, SYS).is_err());
    }

    #[test]
    fn resolve_errors_and_clamps() {
        let topo = topo_i3();
        let flat: Vec<Cpu> = (0..8u32).map(|i| Cpu { id: 256 + i, index: i, class: 0 }).collect();
        assert!(resolve(&Settings::default(), &flat, SYS).is_err()); // not hybrid, nothing set
        let mut s = Settings::default();
        s.affinity = Some(0x1F00); // bits outside the system mask
        assert!(resolve(&s, &topo, SYS).is_err());
        s.affinity = Some(0);
        assert!(resolve(&s, &topo, SYS).is_err());
        let mut t = Settings::default();
        t.affinity = Some(0x0F);
        t.interval_ms = Some(5);
        t.trim_mb = Some(200);
        t.trim_every = Some(1);
        t.trim_ram = Some(250);
        let rt = resolve(&t, &flat, SYS).unwrap();
        assert_eq!(rt.interval_ms, 100); // clamped
        assert_eq!(rt.trim_every, 5); // clamped
        assert_eq!(rt.trim_ram, 100); // clamped
        assert_eq!(rt.trim_bytes, Some(200 * 1024 * 1024));
        t.interval_ms = Some(u64::MAX);
        assert_eq!(resolve(&t, &flat, SYS).unwrap().interval_ms, 3_600_000);
    }

    #[test]
    fn log_defaults() {
        let topo = topo_i3();
        let mut s = Settings::default();
        assert!(resolve(&s, &topo, SYS).unwrap().log.is_none());
        s.hide = true;
        assert!(resolve(&s, &topo, SYS).unwrap().log.is_some());
        s.log = Some("off".to_string());
        assert!(resolve(&s, &topo, SYS).unwrap().log.is_none());
        s.log = Some("x.log".to_string());
        assert_eq!(resolve(&s, &topo, SYS).unwrap().log, Some(PathBuf::from("x.log")));
    }

    #[test]
    fn restore_profile_is_neutral() {
        let p = restore_profile(SYS, true);
        assert_eq!(p.affinity, Some(SYS));
        assert_eq!(p.cpuset, Some(Vec::new()));
        assert_eq!(p.prio, Some(NORMAL_PRIORITY_CLASS));
        assert_eq!(p.eco, Eco::Default);
        assert_eq!(restore_profile(SYS, false).cpuset, None);
    }

    #[test]
    fn short_options() {
        assert_eq!(long_name("-p").as_deref(), Some("priority"));
        assert_eq!(long_name("--trim-every").as_deref(), Some("trim-every"));
        assert_eq!(long_name("junk"), None);
    }

    #[test]
    fn command_line_quoting() {
        assert_eq!(quote_arg("--hide"), "--hide");
        assert_eq!(quote_arg(""), "\"\"");
        assert_eq!(quote_arg("C:\\My Dir\\a.ini"), "\"C:\\My Dir\\a.ini\"");
        assert_eq!(quote_arg("C:\\My Dir\\"), "\"C:\\My Dir\\\\\"");
        assert_eq!(quote_arg("a\"b"), "\"a\\\"b\"");
        assert_eq!(quote_arg("a\\\"b"), "\"a\\\\\\\"b\"");
    }

    #[test]
    fn formatting_helpers() {
        assert_eq!(fmt_ts(2026, 11, 20, 9, 5, 3), "2026-11-20 09:05:03");
        assert_eq!(fmt_code(5), "5");
        assert_eq!(fmt_code(0xC000_0022), "0xC0000022");
        let f: Fails = vec![("io-priority", 0xC000_0022), ("affinity", 5)];
        let d = describe_fails(&f);
        assert!(d.contains("io-priority (error 0xC0000022)"));
        assert!(d.contains("affinity (error 5)"));
        assert!(d.contains("Administrator"));
        assert!(is_gone(&vec![("open", ERROR_INVALID_PARAMETER)]));
        assert!(!is_gone(&vec![("open", 5)]));
        assert!(!is_gone(&Vec::new()));
    }

    #[test]
    fn banner_mentions_everything() {
        let topo = topo_i3();
        let mut s = Settings::default();
        s.lowest = true;
        s.boost = true;
        s.trim_mb = Some(300);
        s.trim_ram = Some(70);
        let b = banner_text(&resolve(&s, &topo, SYS).unwrap());
        for part in ["mode: affinity", "cpus 4,5,6,7", "priority: idle", "io: very-low", "boost: on", "trim: 300 MB", "RAM >= 70%"] {
            assert!(b.contains(part), "missing {part} in {b}");
        }
    }
}
