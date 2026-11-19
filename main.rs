//! chrome-ecore: pins every chrome.exe process to chosen CPU cores (E-cores by default)
//! and optionally forces a priority class. Only chrome.exe is touched. Windows only.

use std::collections::HashSet;
use std::env;
use std::mem::{size_of, zeroed};
use std::process::exit;
use std::ptr::null_mut;
use std::thread::sleep;
use std::time::Duration;

use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::SystemInformation::GetSystemCpuSetInformation;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetPriorityClass, GetProcessAffinityMask, OpenProcess, SetPriorityClass,
    SetProcessAffinityMask, ABOVE_NORMAL_PRIORITY_CLASS, BELOW_NORMAL_PRIORITY_CLASS,
    HIGH_PRIORITY_CLASS, IDLE_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_INFORMATION,
};

/// The only executable name this program will ever touch.
const TARGET: &str = "chrome.exe";

const HELP: &str = "\
chrome-ecore - pins all chrome.exe processes to chosen CPU cores (default: E-cores)

USAGE: chrome-ecore [options]
  -a, --affinity <mask>   hex (0xF0) or decimal CPU mask. Default: auto-detected E-cores
  -c, --cores <list>      CPU list instead of a mask, e.g. 4-7 or 4,5,6,7
  -p, --priority <level>  idle | below | normal | above | high | keep   (default: keep)
  -i, --interval <ms>     scan interval in ms (default 500, min 100)
      --info              show detected CPUs and the E-core mask, then exit
  -h, --help              show this help
";

fn fail(msg: &str) -> ! {
    eprintln!("error: {msg}");
    exit(1);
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

/// Applies affinity (and priority if set) only when the current value differs,
/// so Chrome changing them back gets corrected on the next scan.
fn apply(pid: u32, mask: usize, prio: Option<u32>) -> Result<(), u32> {
    unsafe {
        let h = OpenProcess(
            PROCESS_SET_INFORMATION | PROCESS_QUERY_LIMITED_INFORMATION,
            0,
            pid,
        );
        if h.is_null() {
            return Err(GetLastError());
        }
        let mut result = Ok(());

        let (mut pm, mut sm) = (0usize, 0usize);
        if GetProcessAffinityMask(h, &mut pm, &mut sm) == 0 || pm != mask {
            if SetProcessAffinityMask(h, mask) == 0 {
                result = Err(GetLastError());
            }
        }
        if let Some(p) = prio {
            if GetPriorityClass(h) != p && SetPriorityClass(h, p) == 0 {
                result = Err(GetLastError());
            }
        }

        CloseHandle(h);
        result
    }
}

// ---------- main ----------

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let mut affinity: Option<usize> = None;
    let mut priority: Option<u32> = None;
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
                priority = parse_priority(&v).unwrap_or_else(|e| fail(&e));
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

    let mask = affinity.unwrap_or_else(|| {
        auto.unwrap_or_else(|| {
            fail("no E-cores detected; pass --affinity or --cores")
        })
    });
    let sys = system_affinity_mask();
    if mask == 0 || mask & !sys != 0 {
        fail(&format!(
            "mask 0x{mask:X} is not valid here (allowed bits: 0x{sys:X})"
        ));
    }

    println!(
        "target: {TARGET} | affinity: 0x{mask:X} (cpus {}) | priority: {} | scan: {interval_ms} ms",
        fmt_cores(mask),
        if priority.is_some() { "forced" } else { "keep" }
    );
    println!("running; Ctrl+C to stop");

    let mut seen: HashSet<u32> = HashSet::new();
    loop {
        let pids = chrome_pids();
        for &pid in &pids {
            let res = apply(pid, mask, priority);
            if seen.insert(pid) {
                match res {
                    Ok(()) => println!("pid {pid}: pinned"),
                    Err(e) => eprintln!(
                        "pid {pid}: failed (error {e}); run as Administrator if Chrome is elevated"
                    ),
                }
            }
        }
        seen.retain(|p| pids.contains(p));
        sleep(Duration::from_millis(interval_ms));
    }
}
