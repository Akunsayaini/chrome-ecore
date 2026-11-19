//! chrome-ecore: forces every chrome.exe process onto chosen CPU cores (E-cores by default)
//! and can lower its priority, power (EcoQoS) and memory priority.
//! Only chrome.exe is touched. Windows only.

use std::collections::HashSet;
use std::env;
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::process::exit;
use std::ptr::null_mut;
use std::thread::sleep;
use std::time::Duration;

use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::SystemInformation::GetSystemCpuSetInformation;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetPriorityClass, GetProcessAffinityMask, GetProcessInformation,
    OpenProcess, ProcessMemoryPriority, ProcessPowerThrottling, SetPriorityClass,
    SetProcessAffinityMask, SetProcessInformation, ABOVE_NORMAL_PRIORITY_CLASS,
    BELOW_NORMAL_PRIORITY_CLASS, HIGH_PRIORITY_CLASS, IDLE_PRIORITY_CLASS,
    MEMORY_PRIORITY_BELOW_NORMAL, MEMORY_PRIORITY_INFORMATION, MEMORY_PRIORITY_LOW,
    MEMORY_PRIORITY_MEDIUM, MEMORY_PRIORITY_NORMAL, MEMORY_PRIORITY_VERY_LOW,
    NORMAL_PRIORITY_CLASS, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
    PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_STATE,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_INFORMATION,
};

/// The only executable name this program will ever touch.
const TARGET: &str = "chrome.exe";

const EXEC: u32 = PROCESS_POWER_THROTTLING_EXECUTION_SPEED;

const HELP: &str = "\
chrome-ecore - forces all chrome.exe processes onto chosen CPU cores and lowers their priority

USAGE: chrome-ecore [options]
  -a, --affinity <mask>   hex (0xF0) or decimal CPU mask. Default: auto-detected E-cores
  -c, --cores <list>      CPU list instead of a mask, e.g. 4-7 or 4,5,6,7
  -p, --priority <level>  idle | below | normal | above | high | keep   (default: keep)
  -e, --eco               turn on Efficiency mode (EcoQoS): lower CPU speed, E-core friendly
  -m, --memory <level>    very-low | low | medium | below-normal | normal | keep   (default: keep)
  -l, --lowest            preset: E-cores + idle priority + eco + very-low memory priority
                          (--affinity, --cores, --priority and --memory still override their part)
  -o, --once              apply once to the running Chrome processes, then exit
  -r, --restore           undo: all CPUs, normal priority, default power, normal memory; then exit
  -i, --interval <ms>     scan interval in ms (default 500, min 100)
      --info              show detected CPUs and the E-core mask, then exit
  -h, --help              show this help
";

fn fail(msg: &str) -> ! {
    eprintln!("error: {msg}");
    exit(1);
}

// ---------- settings ----------

#[derive(Clone, Copy, PartialEq)]
enum Eco {
    /// Do not touch power throttling.
    Keep,
    /// Efficiency mode on.
    On,
    /// Give control back to Windows.
    Default,
}

struct Config {
    mask: usize,
    prio: Option<u32>,
    eco: Eco,
    mem: Option<u32>,
}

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
    match s.to_ascii_lowercase().as_str() {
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
    match s.to_ascii_lowercase().as_str() {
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

fn value(args: &[String], i: &mut usize, flag: &str) -> String {
    *i += 1;
    args.get(*i)
        .cloned()
        .unwrap_or_else(|| fail(&format!("{flag} needs a value")))
}

// ---------- CPU topology ----------

/// (logical processor index in group 0, efficiency class). Higher class = faster core.
fn cpu_topology() -> Vec<(u32, u8)> {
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

        let mut out = Vec::new();
        let mut off = 0usize;
        while off + 24 <= bytes.len() {
            let size = u32::from_le_bytes(bytes[off..off + 4].try_into().unwrap()) as usize;
            let typ = u32::from_le_bytes(bytes[off + 4..off + 8].try_into().unwrap());
            if size == 0 {
                break;
            }
            // type 0 = CpuSetInformation. Offsets: Group @12 (u16), LogicalProcessorIndex @14,
            // EfficiencyClass @18.
            if typ == 0 {
                let group = u16::from_le_bytes(bytes[off + 12..off + 14].try_into().unwrap());
                if group == 0 {
                    out.push((bytes[off + 14] as u32, bytes[off + 18]));
                }
            }
            off += size;
        }
        out.sort();
        out
    }
}

/// Mask of the lowest-efficiency-class CPUs. None if the CPU is not hybrid.
fn auto_e_mask(topo: &[(u32, u8)]) -> Option<usize> {
    let min = topo.iter().map(|t| t.1).min()?;
    let max = topo.iter().map(|t| t.1).max()?;
    if min == max {
        return None;
    }
    let mut mask = 0usize;
    for &(idx, class) in topo {
        if class == min && idx < usize::BITS {
            mask |= 1usize << idx;
        }
    }
    Some(mask)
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

/// Applies every setting only when the current value differs, so Chrome changing
/// something back gets corrected on the next scan.
fn apply(pid: u32, cfg: &Config) -> Result<(), u32> {
    unsafe {
        let h = OpenProcess(
            PROCESS_SET_INFORMATION | PROCESS_QUERY_LIMITED_INFORMATION,
            0,
            pid,
        );
        if h.is_null() {
            return Err(GetLastError());
        }
        let mut result: Result<(), u32> = Ok(());

        // CPU affinity
        let (mut pm, mut sm) = (0usize, 0usize);
        if GetProcessAffinityMask(h, &mut pm, &mut sm) == 0 || pm != cfg.mask {
            if SetProcessAffinityMask(h, cfg.mask) == 0 {
                result = Err(GetLastError());
            }
        }

        // Priority class
        if let Some(p) = cfg.prio {
            if GetPriorityClass(h) != p && SetPriorityClass(h, p) == 0 {
                result = Err(GetLastError());
            }
        }

        // Efficiency mode (EcoQoS); other policy bits Chrome may have set are preserved.
        match cfg.eco {
            Eco::Keep => {}
            Eco::On => {
                let cur = eco_get(h);
                let (c, s) = cur.unwrap_or((0, 0));
                let already = cur.is_some() && c & EXEC != 0 && s & EXEC != 0;
                if !already && !eco_set(h, c | EXEC, s | EXEC) {
                    result = Err(GetLastError());
                }
            }
            Eco::Default => {
                let cur = eco_get(h);
                let (c, s) = cur.unwrap_or((0, 0));
                let already = cur.is_some() && c & EXEC == 0;
                if !already && !eco_set(h, c & !EXEC, s & !EXEC) {
                    result = Err(GetLastError());
                }
            }
        }

        // Memory priority
        if let Some(m) = cfg.mem {
            if mem_get(h) != Some(m) && !mem_set(h, m) {
                result = Err(GetLastError());
            }
        }

        CloseHandle(h);
        result
    }
}

/// One scan: applies cfg to every chrome.exe. Logs each new pid once.
/// Returns (ok, failed) for this scan.
fn pass(cfg: &Config, seen: &mut HashSet<u32>) -> (usize, usize) {
    let pids = chrome_pids();
    let (mut ok, mut bad) = (0usize, 0usize);
    for &pid in &pids {
        let res = apply(pid, cfg);
        match res {
            Ok(()) => ok += 1,
            Err(_) => bad += 1,
        }
        if seen.insert(pid) {
            match res {
                Ok(()) => println!("pid {pid}: applied"),
                Err(e) => eprintln!(
                    "pid {pid}: failed (error {e}); run as Administrator if Chrome is elevated"
                ),
            }
        }
    }
    seen.retain(|p| pids.contains(p));
    (ok, bad)
}

// ---------- main ----------

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let mut affinity: Option<usize> = None;
    let mut prio_arg: Option<Option<u32>> = None;
    let mut mem_arg: Option<Option<u32>> = None;
    let mut eco_flag = false;
    let mut lowest = false;
    let mut once = false;
    let mut restore = false;
    let mut interval_ms: u64 = 500;
    let mut info = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                print!("{HELP}");
                return;
            }
            "--info" => info = true,
            "-e" | "--eco" => eco_flag = true,
            "-l" | "--lowest" => lowest = true,
            "-o" | "--once" => once = true,
            "-r" | "--restore" => restore = true,
            "-a" | "--affinity" => {
                let v = value(&args, &mut i, "--affinity");
                affinity = Some(parse_mask(&v).unwrap_or_else(|e| fail(&e)));
            }
            "-c" | "--cores" => {
                let v = value(&args, &mut i, "--cores");
                affinity = Some(parse_cores(&v).unwrap_or_else(|e| fail(&e)));
            }
            "-p" | "--priority" => {
                let v = value(&args, &mut i, "--priority");
                prio_arg = Some(parse_priority(&v).unwrap_or_else(|e| fail(&e)));
            }
            "-m" | "--memory" => {
                let v = value(&args, &mut i, "--memory");
                mem_arg = Some(parse_memory(&v).unwrap_or_else(|e| fail(&e)));
            }
            "-i" | "--interval" => {
                let v = value(&args, &mut i, "--interval");
                interval_ms = v
                    .parse::<u64>()
                    .unwrap_or_else(|_| fail(&format!("bad interval: {v}")))
                    .max(100);
            }
            other => fail(&format!("unknown option '{other}' (see --help)")),
        }
        i += 1;
    }

    let topo = cpu_topology();
    let auto = auto_e_mask(&topo);

    if info {
        for (idx, class) in &topo {
            println!("cpu {idx}: efficiency class {class}");
        }
        match auto {
            Some(m) => println!("E-core mask: 0x{m:X} (cpus {})", fmt_cores(m)),
            None => println!("No E-cores detected (CPU is not hybrid)."),
        }
        return;
    }

    let sys = system_affinity_mask();

    if restore {
        let cfg = Config {
            mask: sys,
            prio: Some(NORMAL_PRIORITY_CLASS),
            eco: Eco::Default,
            mem: Some(MEMORY_PRIORITY_NORMAL),
        };
        let mut seen = HashSet::new();
        let (ok, bad) = pass(&cfg, &mut seen);
        if ok + bad == 0 {
            println!("chrome.exe is not running; nothing to restore.");
        } else {
            println!(
                "restored {ok} process(es) to all CPUs (0x{sys:X}), normal priority, default power, normal memory priority; {bad} failed."
            );
            println!("If chrome-ecore is still running in another window, stop it (Ctrl+C) or it will re-apply.");
        }
        return;
    }

    let mask = affinity.unwrap_or_else(|| {
        auto.unwrap_or_else(|| fail("no E-cores detected; pass --affinity or --cores"))
    });
    if mask == 0 || mask & !sys != 0 {
        fail(&format!(
            "mask 0x{mask:X} is not valid here (allowed bits: 0x{sys:X})"
        ));
    }

    let prio = match prio_arg {
        Some(p) => p,
        None if lowest => Some(IDLE_PRIORITY_CLASS),
        None => None,
    };
    let mem = match mem_arg {
        Some(m) => m,
        None if lowest => Some(MEMORY_PRIORITY_VERY_LOW),
        None => None,
    };
    let eco = if eco_flag || lowest { Eco::On } else { Eco::Keep };
    let cfg = Config {
        mask,
        prio,
        eco,
        mem,
    };

    if once {
        let mut seen = HashSet::new();
        let (ok, bad) = pass(&cfg, &mut seen);
        if ok + bad == 0 {
            println!("chrome.exe is not running; nothing applied.");
        } else {
            println!("done: {ok} applied, {bad} failed.");
        }
        return;
    }

    println!(
        "target: {TARGET} | affinity: 0x{mask:X} (cpus {}) | priority: {} | eco: {} | memory: {} | scan: {interval_ms} ms",
        fmt_cores(mask),
        prio_label(cfg.prio),
        if cfg.eco == Eco::On { "on" } else { "keep" },
        mem_label(cfg.mem),
    );
    println!("running; Ctrl+C to stop");

    let mut seen: HashSet<u32> = HashSet::new();
    loop {
        pass(&cfg, &mut seen);
        sleep(Duration::from_millis(interval_ms));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn priority_and_memory_parsing() {
        assert_eq!(parse_priority("low"), Ok(Some(IDLE_PRIORITY_CLASS)));
        assert_eq!(parse_priority("IDLE"), Ok(Some(IDLE_PRIORITY_CLASS)));
        assert_eq!(parse_priority("keep"), Ok(None));
        assert!(parse_priority("realtime").is_err());
        assert_eq!(parse_memory("very-low"), Ok(Some(MEMORY_PRIORITY_VERY_LOW)));
        assert_eq!(parse_memory("keep"), Ok(None));
        assert!(parse_memory("zero").is_err());
        assert_eq!(prio_label(Some(IDLE_PRIORITY_CLASS)), "idle");
        assert_eq!(mem_label(Some(MEMORY_PRIORITY_VERY_LOW)), "very-low");
    }

    #[test]
    fn e_core_mask_detection() {
        // i3-1215U style: 2 P-cores with HT (cpus 0-3, class 1) + 4 E-cores (cpus 4-7, class 0)
        let topo: Vec<(u32, u8)> = (0..4).map(|i| (i, 1)).chain((4..8).map(|i| (i, 0))).collect();
        assert_eq!(auto_e_mask(&topo), Some(0xF0));
        // non-hybrid CPU
        let flat: Vec<(u32, u8)> = (0..8).map(|i| (i, 0)).collect();
        assert_eq!(auto_e_mask(&flat), None);
        assert_eq!(auto_e_mask(&[]), None);
        assert_eq!(fmt_cores(0xF0), "4,5,6,7");
    }
}
