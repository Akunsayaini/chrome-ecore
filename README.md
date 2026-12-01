# Disclaimer

This is fully made with Claude Sonnet 5.5 with just one shot and without any planning.

# chrome-ecore: How to Use

Nov 20, 2026 · @Claude

chrome-ecore keeps every Chrome process on your E-cores at the lowest priority. Every command below is typed in PowerShell, in the folder that holds `chrome-ecore.exe`.

## Quick start

Five steps put Chrome on the E-cores at the lowest settings.

1. Put `chrome-ecore.exe` in a folder it can stay in, for example `C:\Tools\chrome-ecore`.
2. Open that folder, click the address bar, type `powershell`, press Enter.
3. Run `.\chrome-ecore.exe --info`. It lists your CPUs and the E-core mask; on a hybrid Intel CPU you should see the E-cores, for example `cpus 4,5,6,7`.
4. Run `.\chrome-ecore.exe --lowest`. Chrome now runs only on the E-cores at idle priority, very-low I/O and memory priority, in Efficiency mode.
5. Leave the window open (minimize it) and use Chrome. Press Ctrl+C in the window to stop; Chrome is put back to normal automatically.

## Run it permanently

Install once and it starts hidden every time you log in to Windows.

1. Move the exe to the folder it will live in. Moving it later breaks the start-up entry.
2. In PowerShell in that folder, run `.\chrome-ecore.exe --lowest --install`.
3. Start it now without rebooting: `.\chrome-ecore.exe --hide`.
4. Check it: `.\chrome-ecore.exe --info` should print `running: yes`.

`--install` saves your options to `chrome-ecore.ini` next to the exe and adds a start-at-login entry for your Windows user; no Administrator rights are needed. A console window may flash for a moment at login before the program hides. Hidden mode writes a log to `chrome-ecore.log` next to the exe.

To change settings later, edit `chrome-ecore.ini` in Notepad, run `.\chrome-ecore.exe --stop`, then `.\chrome-ecore.exe --hide`. You can also run `--install` again with new options, but options already in the ini are kept: turn one off by editing the ini or by adding `--no-lowest` (or `--no-boost`, `--no-eco`).

## Every option

Options go after the exe name. Settings can also be written in `chrome-ecore.ini` as `name = value` (for example `priority = idle`); anything typed on the command line overrides the ini.

### Settings

| Option | Values | What it does |
| --- | --- | --- |
| `-c`, `--cores <list>` | `4-7`, `4,5,6,7`, `0,2-3` | CPUs Chrome may use. Default: the auto-detected E-cores. |
| `-a`, `--affinity <mask>` | `0xF0`, `240` | Same as `--cores`, written as a mask. |
| `--mode <m>` | `affinity` (default), `cpuset`, `both` | Hard CPU affinity, soft Windows CPU Sets, or both. |
| `-p`, `--priority <level>` | `idle` (same as `low`), `below`, `normal`, `above`, `high`, `keep` | Windows priority class. Default `keep`. `idle` is the lowest. |
| `--io <level>` | `very-low`, `low`, `normal`, `keep` | Disk I/O priority. Default `keep`. |
| `-m`, `--memory <level>` | `very-low`, `low`, `medium`, `below-normal`, `normal`, `keep` | Memory priority. Default `keep`. |
| `-e`, `--eco` | flag | Efficiency mode (EcoQoS). |
| `-l`, `--lowest` | flag | Preset: E-cores, idle priority, very-low I/O, very-low memory, Efficiency mode. Any of those options you add still wins. |
| `--boost` | flag | While a Chrome window is in front: all CPUs, normal priority, normal I/O and memory, default power. Back to your settings when it is not. |
| `--boost-cores <list>` | same as `--cores` | CPUs used while Chrome is in front. Default: all. |
| `--boost-priority <level>` | same as `--priority` | Priority while Chrome is in front. Default `normal`. |
| `--trim <MB>` | a number, `0` or `off` | Every `--trim-every` seconds, empty the RAM of Chrome processes using more than this many MB, only while Chrome is not in front. Default off. |
| `--trim-every <sec>` | a number | Seconds between trims. Default 30, minimum 5. |
| `--trim-ram <pct>` | 0 to 100 | Only trim while total system RAM use is at least this percent. Default 0 (always). |
| `-i`, `--interval <ms>` | 100 to 3600000 | How often Chrome is rescanned. Default 500. |
| `--log <file>` | a path, or `off` | Log file. Default: `chrome-ecore.log` next to the exe when `--hide` is used, none otherwise. |
| `--hide` | flag | Run in the background with no window. |
| `--keep-on-exit` | flag | Do not undo the settings when the program stops. |
| `--no-<flag>` | `--no-eco`, `--no-lowest`, `--no-boost`, `--no-hide`, `--no-keep-on-exit` | Turns a flag off, for example one set in the ini. |

### Actions

| Action | What it does |
| --- | --- |
| (none) | Run and keep applying the settings until stopped. |
| `-o`, `--once` | Apply once to the running Chrome processes and exit. Nothing is undone afterwards; use `--restore`. |
| `-r`, `--restore` | Put Chrome back to all CPUs, normal priority, normal I/O, default power and normal memory priority, then exit. A running copy would re-apply, so stop it first. |
| `--stop` | Stop the running copy. It undoes its settings unless `--keep-on-exit` is set. |
| `--install` | Save the settings to the ini and add the start-at-login entry. |
| `--uninstall` | Remove the start-at-login entry. |
| `--write-config` | Save the settings to the ini and exit. |
| `--info` | Show each CPU with its efficiency class, the E-core mask, whether a copy is running, and which config file was loaded. |
| `--config <path>` | Use another ini file. |
| `--no-config` | Ignore the ini. |
| `-h`, `--help` | Print the option list. |

## What each feature does

Each feature is one setting, and `--lowest` turns most of them on at once.

**E-core pinning.** Chrome processes can only run on the CPUs you list, so the P-cores stay free for other programs. Without `--cores`, the program picks the CPUs with the lowest efficiency class, which are the E-cores on a hybrid Intel CPU. Run `--info` to see them.

**CPU Sets (`--mode cpuset`).** Uses Windows CPU Sets instead of hard affinity; Process Lasso offers the same choice for hybrid CPUs. Try it if hard affinity causes problems. `--mode both` applies both.

**Priority.** When programs compete for the same CPU, the higher priority runs first. `idle` is the lowest level this program can set. Realtime is deliberately not offered because it can freeze the PC.

**I/O priority (`--io`).** `very-low` makes Chrome's disk reads and writes wait behind other programs' disk work, so Chrome can feel slow while the disk is busy.

**Memory priority (`--memory`).** `very-low` makes Windows take RAM back from Chrome first when memory is short, so tabs may reload slower.

**Efficiency mode (`--eco`).** Windows runs the process at lower CPU speed and prefers E-cores. On Windows 11, the Processes tab of Task Manager shows a leaf icon for processes in this mode.

**Boost (`--boost`).** Chrome gets a normal profile while one of its windows is in front, then your lowest settings when you switch away. It reacts within one scan interval (500 ms by default).

**RAM trim (`--trim`).** Empties the working set of big Chrome processes so Windows can reuse that RAM. Chrome refills it when needed, so the effect is temporary, and it never trims while Chrome is in front.

**Automatic undo.** When the program stops (Ctrl+C, `--stop`, closing the window), every Chrome process gets all CPUs, normal priority, normal I/O, default power and normal memory priority back. `--keep-on-exit` skips this.

**Keeping settings applied.** The program rescans every 500 ms, applies the settings to new Chrome processes and corrects any value Chrome changes back. New processes also inherit CPU affinity, and idle or below-normal priority, from the process that starts them. The program itself runs at below-normal priority in Efficiency mode.

**Config file, hidden mode, start at login, log.** `chrome-ecore.ini` holds the settings, `--hide` runs with no window, `--install` starts it at login, and `chrome-ecore.log` records failures, window-focus changes, trims and stops.

## Ready-made commands

Copy one line into PowerShell. Add `--install` to any of them to make it permanent.

| Goal | Command |
| --- | --- |
| Lowest everything on the E-cores | `.\chrome-ecore.exe --lowest` |
| Lowest, but normal while you use Chrome | `.\chrome-ecore.exe --lowest --boost` |
| E-cores only, gentler (below-normal priority, Efficiency mode) | `.\chrome-ecore.exe --priority below --eco` |
| Lowest, but smoother background audio and video | `.\chrome-ecore.exe --lowest --priority below --io normal` |
| Only 2 of the 4 E-cores | `.\chrome-ecore.exe --lowest --cores 4-5` |
| Soft CPU Sets instead of hard affinity | `.\chrome-ecore.exe --lowest --mode cpuset` |
| Also free RAM when memory is above 75% | `.\chrome-ecore.exe --lowest --trim 300 --trim-ram 75` |
| Everything, hidden, at every login | `.\chrome-ecore.exe --lowest --boost --trim 300 --trim-ram 75 --install` |
| Apply once to the open Chrome, then exit | `.\chrome-ecore.exe --once --lowest` |

Use your own CPU numbers in `--cores` if `--info` shows different E-cores. After `--once`, nothing undoes the change until you run `.\chrome-ecore.exe --restore` or restart Chrome.

## Check that it works

Task Manager shows priority and CPUs; the log shows everything else.

1. Open Chrome, then press Ctrl+Shift+Esc to open Task Manager and click the **Details** tab.
2. Right-click a column header, choose **Select columns**, tick **Base priority**, click OK. The `chrome.exe` rows should say **Low**.
3. Right-click a `chrome.exe` row, choose **Set affinity**. Only your E-cores (for example CPU 4 to 7) should be ticked. Click Cancel to leave it unchanged.
4. On Windows 11, open the **Processes** tab; Chrome should show a leaf icon (Efficiency mode).

Task Manager does not show I/O or memory priority. The log is `chrome-ecore.log` next to the exe (written in hidden mode, or whenever you use `--log <file>`). Each line starts with the date and time. Read the first `start |` line to see the settings in use, `failed:` lines for anything that could not be applied, `Chrome is in front` and `Chrome is in the background` lines when `--boost` switches profiles, `trimmed` lines for RAM trims, and `stopped; restored` when the program ends. A log over 512 KB is moved to `chrome-ecore.log.old`.

To see messages live instead, stop the hidden copy (`.\chrome-ecore.exe --stop`) and run the same options without `--hide`; the window prints `pid ...: applied` for each Chrome process.

## Undo everything

The program only changes running Chrome processes in memory and never edits Chrome's files, so every change can be reversed.

1. Stop the program and undo its settings: `.\chrome-ecore.exe --stop` (or press Ctrl+C in its window). Chrome gets all CPUs, normal priority, normal I/O, default power and normal memory priority back.
2. If the program was killed, or you used `--once` or `--keep-on-exit`, run `.\chrome-ecore.exe --restore` instead.
3. Remove the start-at-login entry: `.\chrome-ecore.exe --uninstall`.
4. Delete `chrome-ecore.exe`, `chrome-ecore.ini` and `chrome-ecore.log`.

If anything still looks wrong, close Chrome completely (end every `chrome.exe` in Task Manager) and open it again; a fresh Chrome starts with default settings. Restarting Windows also resets everything.

## Troubleshooting

Most problems are one of these.

| What you see | What to do |
| --- | --- |
| `chrome-ecore is already running` | Run `.\chrome-ecore.exe --stop`, then start it again. |
| `no E-cores detected; set 'cores' or 'affinity'` | Your CPU is not hybrid, or Windows did not report it. Run `--info`, then pass the CPUs yourself with `--cores`. |
| `failed: ... access denied` | Chrome or the running copy was started as Administrator. Open PowerShell as Administrator and run the command again. |
| `--stop` says it could not signal the running copy | The running copy is elevated. Run `--stop` from an Administrator PowerShell. |
| Nothing prints after `running` | Chrome is not open. Open it; a `pid ...: applied` line appears for each Chrome process. |
| Windows SmartScreen or an antivirus warns about the exe | The exe is unsigned and changes other processes, which triggers warnings. You built it from your own GitHub repo. In SmartScreen click **More info**, then **Run anyway**. To clear a download block, right-click the exe, choose Properties, tick **Unblock**, click OK. |
| Chrome feels slow, or video and audio stutter | Stop the program and use gentler settings: `--priority below --io normal`, or add `--boost` so Chrome is normal while it is in front. |
| The hidden copy does not start | Run the same options without `--hide` to see the error, and read `chrome-ecore.log`. `--info` prints `running: yes` or `running: no`. |
| `chrome-ecore.ini: config line N: ...` | That line of the ini is wrong. Fix it, or delete the ini and run `--install` again. |
| Changes to the ini do nothing | Settings are read when the program starts. Run `--stop`, then `--hide`. |
| It no longer starts at login after you moved the exe | Run `--install` again from the new folder. |

## Limits

The program manages `chrome.exe` and nothing else, and a few things are outside what it does.

- Only processes named `chrome.exe` are touched. Edge, Brave and other browsers are not affected.
- It must keep running to apply settings to new Chrome processes and to correct values Chrome changes back. When it stops, Chrome is restored unless you used `--keep-on-exit`.
- It works on Windows 10 and 11. CPU Sets need Windows 10 version 1607 or newer, and Efficiency mode needs version 1709 or newer.
- It uses the first processor group only (up to 64 logical CPUs).
- Auto-detection picks the lowest efficiency class. On CPUs with more than two classes (for example low-power E-cores, E-cores and P-cores), that selects only the lowest class, so set `--cores` yourself.
- Not included: ProBalance, a CPU limiter, a watchdog, and a tray icon or window. They would need other processes, nested job objects or killing Chrome.
- This build was type-checked and unit-tested but not run on a real Windows PC before you got it. If a setting fails, the log or console names it; send the error text and it can be fixed.
