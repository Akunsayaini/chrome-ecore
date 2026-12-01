# disclaimer
Fully made by Claude Sonnet 5.5 without any planning with just one shot.

# chrome-ecore

![build](https://github.com/Akunsayaini/chrome-ecore/actions/workflows/build.yml/badge.svg)

Keeps every `chrome.exe` on your E-cores at the lowest priority, and puts everything back to normal when you stop it. It only touches Chrome. Windows 10 and 11, no installer, no Administrator rights needed (unless Chrome itself runs as Administrator).

## 1. Get the exe

1. Open the **Actions** tab of this repo and click the newest run with a green tick.
2. Scroll down to **Artifacts**, click **chrome-ecore**, and a zip downloads (you must be signed in to GitHub).
3. Unzip it and put `chrome-ecore.exe` in a folder it can stay in, for example `C:\Tools\chrome-ecore`.

Windows SmartScreen may warn because the exe is unsigned. Click **More info**, then **Run anyway**.

## 2. Quick start

1. Open the folder, click the address bar, type `powershell`, press Enter.
2. Run `.\chrome-ecore.exe --info`. It lists your CPUs; on a hybrid Intel CPU the E-cores show up, for example `cpus 4,5,6,7`.
3. Run `.\chrome-ecore.exe --lowest`.
4. Minimize the window and use Chrome. Press Ctrl+C in the window to stop; Chrome is put back to normal automatically.

`--lowest` means: E-cores only, idle priority (the lowest), very-low disk and memory priority, Efficiency mode.

## 3. Common commands

Type one line in PowerShell, in the folder with the exe.

| Goal | Command |
| --- | --- |
| Lowest everything on the E-cores | `.\chrome-ecore.exe --lowest` |
| Lowest, but normal while you are using Chrome | `.\chrome-ecore.exe --lowest --boost` |
| Gentler: below-normal priority and Efficiency mode | `.\chrome-ecore.exe --priority below --eco` |
| Lowest, but smoother background audio and video | `.\chrome-ecore.exe --lowest --priority below --io normal` |
| Use only 2 of the 4 E-cores | `.\chrome-ecore.exe --lowest --cores 4-5` |
| Soft CPU Sets instead of hard affinity | `.\chrome-ecore.exe --lowest --mode cpuset` |
| Also free RAM when memory use is above 75% | `.\chrome-ecore.exe --lowest --trim 300 --trim-ram 75` |
| Apply once to the open Chrome, then exit | `.\chrome-ecore.exe --once --lowest` |

Use your own CPU numbers in `--cores` if `--info` shows different E-cores.

## 4. Stop and undo

The program only changes running Chrome processes in memory and never edits Chrome's files, so everything can be reversed.

1. Press Ctrl+C in its window, or run `.\chrome-ecore.exe --stop` if it runs hidden. Chrome gets all CPUs, normal priority, normal I/O, default power and normal memory priority back.
2. If you used `--once` or `--keep-on-exit`, or the program was killed, run `.\chrome-ecore.exe --restore`.
3. If you set it to start at login, run `.\chrome-ecore.exe --uninstall`.
4. Delete `chrome-ecore.exe`, `chrome-ecore.ini` and `chrome-ecore.log`.

Closing Chrome completely and opening it again also gives you a fresh Chrome with default settings.

## 5. Run it at every login

1. Move the exe to the folder it will live in. Moving it later breaks the start-up entry.
2. Run `.\chrome-ecore.exe --lowest --install`. This saves your options to `chrome-ecore.ini` next to the exe and adds a start-at-login entry for your Windows user.
3. Start it now without rebooting: `.\chrome-ecore.exe --hide`.
4. Check it: `.\chrome-ecore.exe --info` should print `running: yes`.

To change settings later, edit `chrome-ecore.ini` in Notepad, run `.\chrome-ecore.exe --stop`, then `.\chrome-ecore.exe --hide`. Hidden mode writes a log to `chrome-ecore.log` next to the exe.

## 6. Check that it works

1. With Chrome open, press Ctrl+Shift+Esc and click the **Details** tab.
2. Right-click a column header, choose **Select columns**, tick **Base priority**, click OK. The `chrome.exe` rows should say **Low**.
3. Right-click a `chrome.exe` row and choose **Set affinity**. Only your E-cores should be ticked. Click Cancel to leave it unchanged.
4. On Windows 11, the **Processes** tab shows a leaf icon on Chrome (Efficiency mode).

Task Manager does not show disk or memory priority; the log does.

## Reference

<details>
<summary><b>All options</b></summary>

Settings go after the exe name. They can also be written in `chrome-ecore.ini` as `name = value` (for example `priority = idle`); anything typed on the command line overrides the ini.

| Option | Values | What it does |
| --- | --- | --- |
| `-c`, `--cores <list>` | `4-7`, `4,5,6,7`, `0,2-3` | CPUs Chrome may use. Default: the auto-detected E-cores. |
| `-a`, `--affinity <mask>` | `0xF0`, `240` | Same as `--cores`, written as a mask. |
| `--mode <m>` | `affinity` (default), `cpuset`, `both` | Hard CPU affinity, soft Windows CPU Sets, or both. |
| `-p`, `--priority <level>` | `idle` (same as `low`), `below`, `normal`, `above`, `high`, `keep` | Windows priority class. Default `keep`. `idle` is the lowest. |
| `--io <level>` | `very-low`, `low`, `normal`, `keep` | Disk I/O priority. Default `keep`. |
| `-m`, `--memory <level>` | `very-low`, `low`, `medium`, `below-normal`, `normal`, `keep` | Memory priority. Default `keep`. |
| `-e`, `--eco` | flag | Efficiency mode (EcoQoS). |
| `-l`, `--lowest` | flag | Preset: E-cores, idle priority, very-low I/O, very-low memory, Efficiency mode. Options you add still win. |
| `--boost` | flag | While a Chrome window is in front: all CPUs, normal priority, normal I/O and memory. Your settings return when you switch away. |
| `--boost-cores <list>` | same as `--cores` | CPUs used while Chrome is in front. Default: all. |
| `--boost-priority <level>` | same as `--priority` | Priority while Chrome is in front. Default `normal`. |
| `--trim <MB>` | a number, `0` or `off` | Every `--trim-every` seconds, empty the RAM of Chrome processes using more than this many MB, only while Chrome is not in front. Default off. |
| `--trim-every <sec>` | a number | Seconds between trims. Default 30, minimum 5. |
| `--trim-ram <pct>` | 0 to 100 | Only trim while total RAM use is at least this percent. Default 0 (always). |
| `-i`, `--interval <ms>` | 100 to 3600000 | How often Chrome is rescanned. Default 500. |
| `--log <file>` | a path, or `off` | Log file. Default: `chrome-ecore.log` next to the exe with `--hide`, none otherwise. |
| `--hide` | flag | Run in the background with no window. |
| `--keep-on-exit` | flag | Do not undo the settings when the program stops. |
| `--no-<flag>` | `--no-eco`, `--no-lowest`, `--no-boost`, `--no-hide`, `--no-keep-on-exit` | Turns a flag off, for example one set in the ini. |

Actions:

| Action | What it does |
| --- | --- |
| (none) | Run and keep applying the settings until stopped. |
| `-o`, `--once` | Apply once to the running Chrome processes and exit. Nothing is undone afterwards; use `--restore`. |
| `-r`, `--restore` | Put Chrome back to normal, then exit. A running copy would re-apply, so stop it first. |
| `--stop` | Stop the running copy. It undoes its settings unless `--keep-on-exit` is set. |
| `--install` | Save the settings to the ini and add the start-at-login entry. |
| `--uninstall` | Remove the start-at-login entry. |
| `--write-config` | Save the settings to the ini and exit. |
| `--info` | Show each CPU with its efficiency class, the E-core mask, whether a copy is running, and which ini was loaded. |
| `--config <path>` | Use another ini file. |
| `--no-config` | Ignore the ini. |
| `-h`, `--help` | Print the option list. |

</details>

<details>
<summary><b>What each feature does</b></summary>

| Feature | What it does |
| --- | --- |
| E-core pinning | Chrome can only run on the CPUs you list, so the P-cores stay free for other programs. Without `--cores`, the CPUs with the lowest efficiency class are used, which are the E-cores on a hybrid Intel CPU. |
| CPU Sets (`--mode cpuset`) | Windows CPU Sets instead of hard affinity. Try it if hard affinity causes problems. |
| Priority | When programs compete for the CPU, the higher priority runs first. `idle` is the lowest this program sets. Realtime is not offered because it can freeze the PC. |
| I/O priority (`--io`) | `very-low` makes Chrome's disk reads and writes wait behind other programs, so Chrome can feel slow while the disk is busy. |
| Memory priority (`--memory`) | `very-low` makes Windows take RAM back from Chrome first when memory is short, so tabs may reload slower. |
| Efficiency mode (`--eco`) | Windows runs the process at lower CPU speed and prefers E-cores. |
| Boost (`--boost`) | Chrome gets a normal profile while one of its windows is in front, then your lowest settings when you switch away. It reacts within one scan interval. |
| RAM trim (`--trim`) | Empties the working set of big Chrome processes so Windows can reuse that RAM. Chrome refills it when needed, so the effect is temporary. |
| Automatic undo | When the program stops, every Chrome process gets its normal settings back. `--keep-on-exit` skips this. |
| Keeping settings applied | The program rescans every 500 ms, applies the settings to new Chrome processes and corrects any value Chrome changes back. New processes also inherit affinity, and idle or below-normal priority, from the process that starts them. |
| Log | `chrome-ecore.log` records failures, window-focus changes, trims and stops. A log over 512 KB is moved to `chrome-ecore.log.old`. |

</details>

<details>
<summary><b>Troubleshooting</b></summary>

| What you see | What to do |
| --- | --- |
| `chrome-ecore is already running` | Run `.\chrome-ecore.exe --stop`, then start it again. |
| `no E-cores detected; set 'cores' or 'affinity'` | Your CPU is not hybrid, or Windows did not report it. Run `--info`, then pass the CPUs yourself with `--cores`. |
| `failed: ... access denied` | Chrome or the running copy was started as Administrator. Open PowerShell as Administrator and run the command again. |
| `--stop` says it could not signal the running copy | The running copy is elevated. Run `--stop` from an Administrator PowerShell. |
| Nothing prints after `running` | Chrome is not open. Open it; a `pid ...: applied` line appears for each Chrome process. |
| SmartScreen or an antivirus warns about the exe | The exe is unsigned and changes other processes. Click **More info**, then **Run anyway**. To clear a download block, right-click the exe, choose Properties, tick **Unblock**, click OK. |
| Chrome feels slow, or video and audio stutter | Use gentler settings: `--priority below --io normal`, or add `--boost` so Chrome is normal while it is in front. |
| The hidden copy does not start | Run the same options without `--hide` to see the error, and read `chrome-ecore.log`. |
| `chrome-ecore.ini: config line N: ...` | That line of the ini is wrong. Fix it, or delete the ini and run `--install` again. |
| Changes to the ini do nothing | Settings are read when the program starts. Run `--stop`, then `--hide`. |
| It stopped starting at login after you moved the exe | Run `--install` again from the new folder. |

</details>

<details>
<summary><b>Limits</b></summary>

- Only processes named `chrome.exe` are touched. Edge, Brave and other browsers are not affected.
- It must keep running to apply settings to new Chrome processes. When it stops, Chrome is restored unless you used `--keep-on-exit`.
- CPU Sets need Windows 10 version 1607 or newer, and Efficiency mode needs version 1709 or newer.
- It uses the first processor group only (up to 64 logical CPUs).
- Auto-detection picks the lowest efficiency class. On CPUs with more than two classes, set `--cores` yourself.
- Not included: ProBalance, a CPU limiter, a watchdog, and a tray icon or window.

</details>

## About

This is fully made with Claude Sonnet 5.5 with just one shot and without any planning.

It is built by GitHub Actions on Windows and passes its unit tests, but it has not been tried on many PCs. If a setting fails, the console or `chrome-ecore.log` names it; open an issue with that text.
