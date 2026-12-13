#requires -Version 7
<#
Passive resource benchmark of a running app. Reads Windows performance counters only:
nothing is injected, attached, elevated or sent to any process, so it is safe to run
beside a game with kernel anti-cheat. Method and limits: docs/benchmarks.md.

  .\bench.ps1 -Label medal -PathPattern '*\AppData\Local\Medal\*' -UiPattern '^Medal$' -Context bf6
  .\bench.ps1 -Label shadowplay -PathPattern '*\NVIDIA Corporation\*' -ExcludePattern '*\NVIDIA Broadcast\*' -NamePattern '^nvcontainer$'

Every list parameter also takes one comma-separated string, which is what arrives from
`pwsh -File` (`pwsh bench.ps1 ...` typed at a prompt). A pattern therefore holds no comma.
#>
param(
    # Names the run; results land in <OutDir>\<Label>-<yyyyMMdd-HHmm>\.
    [Parameter(Mandatory)][string]$Label,
    # Wildcards on executable paths. Matching processes and all their descendants are measured.
    [string[]]$PathPattern = @(),
    # Regexes on process name, matched whether or not the path can be read: a service's path
    # cannot be without elevation, its counters can. Matches and their descendants are measured.
    [string[]]$NamePattern = @(),
    # Wildcards on executable paths never measured, even under a pattern above or as a descendant.
    [string[]]$ExcludePattern = @(),
    # Regex on process name. Matches form the "ui" group, everything else "recorder".
    [string]$UiPattern = '',
    # Process names (no .exe) recorded as load context, e.g. the game being captured.
    [string[]]$Context = @(),
    # Seconds to sample for. One sample takes about a second.
    [int]$Duration = 300,
    # Free-form facts about the run (app version, capture settings) copied into the summary.
    [hashtable]$Conditions = @{},
    [string]$OutDir = (Join-Path $PSScriptRoot 'results')
)

function Split-List([string[]]$items) {
    @($items | ForEach-Object { $_ -split ',' } | ForEach-Object { $_.Trim() } | Where-Object { $_ })
}
$PathPattern = @(Split-List $PathPattern)
$NamePattern = @(Split-List $NamePattern)
$ExcludePattern = @(Split-List $ExcludePattern)
$Context = @(Split-List $Context)
if (-not ($PathPattern.Count + $NamePattern.Count)) { throw 'give -PathPattern or -NamePattern' }
foreach ($r in @($NamePattern) + @($UiPattern | Where-Object { $_ })) { $null = [regex]::new($r) }

# Get-Counter re-expands every wildcard on each call (half a minute and most of a core for
# these sets), so the counters are read through one PDH query held open for the whole run.
Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;

namespace Echo {
    public sealed class PdhQuery : IDisposable {
        [DllImport("pdh.dll", CharSet = CharSet.Unicode)] static extern int PdhOpenQueryW(string source, IntPtr user, out IntPtr query);
        [DllImport("pdh.dll", CharSet = CharSet.Unicode)] static extern int PdhAddEnglishCounterW(IntPtr query, string path, IntPtr user, out IntPtr counter);
        [DllImport("pdh.dll")] static extern int PdhCollectQueryData(IntPtr query);
        [DllImport("pdh.dll", CharSet = CharSet.Unicode)] static extern int PdhGetFormattedCounterArrayW(IntPtr counter, uint format, ref uint size, out uint count, IntPtr buffer);
        [DllImport("pdh.dll")] static extern int PdhCloseQuery(IntPtr query);

        const uint Format = 0x200 | 0x8000;                    // double, not capped at 100
        const int MoreData = unchecked((int)0x800007D2);
        const int ItemSize = 24;                               // PDH_FMT_COUNTERVALUE_ITEM_W on x64

        IntPtr query;
        readonly Dictionary<string, IntPtr> counters = new Dictionary<string, IntPtr>();

        public PdhQuery() {
            int r = PdhOpenQueryW(null, IntPtr.Zero, out query);
            if (r != 0) throw new InvalidOperationException("PdhOpenQuery failed 0x" + r.ToString("X8"));
        }

        public bool Add(string key, string path) {
            IntPtr h;
            if (PdhAddEnglishCounterW(query, path, IntPtr.Zero, out h) != 0) return false;
            counters[key] = h;
            return true;
        }

        public int Collect() { return PdhCollectQueryData(query); }

        // Instance name (lower case) -> value. Empty when the counter has no valid data.
        public Dictionary<string, double> Read(string key) {
            var result = new Dictionary<string, double>(StringComparer.Ordinal);
            IntPtr h;
            if (!counters.TryGetValue(key, out h)) return result;
            for (int attempt = 0; attempt < 3; attempt++) {
                uint size = 0, count;
                if (PdhGetFormattedCounterArrayW(h, Format, ref size, out count, IntPtr.Zero) != MoreData || size == 0) return result;
                IntPtr buffer = Marshal.AllocHGlobal((int)size);
                try {
                    int r = PdhGetFormattedCounterArrayW(h, Format, ref size, out count, buffer);
                    if (r == MoreData) continue;               // an instance appeared between the two calls
                    if (r != 0) return result;
                    for (int i = 0; i < count; i++) {
                        IntPtr item = IntPtr.Add(buffer, i * ItemSize);
                        int status = Marshal.ReadInt32(item, 8);
                        if (status != 0 && status != 1) continue;
                        string name = Marshal.PtrToStringUni(Marshal.ReadIntPtr(item)).ToLowerInvariant();
                        double value = BitConverter.Int64BitsToDouble(Marshal.ReadInt64(item, 16));
                        double old;
                        result[name] = result.TryGetValue(name, out old) ? old + value : value;
                    }
                    return result;
                } finally { Marshal.FreeHGlobal(buffer); }
            }
            return result;
        }

        public void Dispose() { if (query != IntPtr.Zero) { PdhCloseQuery(query); query = IntPtr.Zero; } }
    }

    // A process's executable path, asked of Windows by process id
    // (SystemProcessIdInformation): the process is never opened. Get-Process's Path opens
    // it to read its module list, out of its memory, which a game under anti-cheat must
    // never have done to it. As crates/recorder/src/foreground.rs reads one. Null where
    // Windows gives none.
    public static class ProcessPath {
        [StructLayout(LayoutKind.Sequential)]
        struct ImageOf {
            public IntPtr Process;
            public ushort Bytes;                               // a UNICODE_STRING
            public ushort Room;
            public IntPtr Letters;
        }

        [DllImport("ntdll.dll")] static extern int NtQuerySystemInformation(int what, ref ImageOf info, int length, IntPtr returned);
        [DllImport("kernel32.dll", CharSet = CharSet.Unicode)] static extern uint QueryDosDeviceW(string device, char[] target, int room);

        const int ProcessImage = 0x58;
        const int Room = 2048;
        static List<KeyValuePair<string, string>> drives;     // \Device\HarddiskVolume4 -> D:

        public static string Of(int process) {
            IntPtr letters = Marshal.AllocHGlobal(Room);
            try {
                var image = new ImageOf { Process = (IntPtr)process, Room = Room, Letters = letters };
                if (NtQuerySystemInformation(ProcessImage, ref image, Marshal.SizeOf(typeof(ImageOf)), IntPtr.Zero) < 0) return null;
                return WithDriveLetter(Marshal.PtrToStringUni(letters, image.Bytes / 2));
            } finally { Marshal.FreeHGlobal(letters); }
        }

        // Windows gives the path by disk (\Device\HarddiskVolume4\...).
        static string WithDriveLetter(string byDisk) {
            if (drives == null) {
                drives = new List<KeyValuePair<string, string>>();
                var target = new char[512];
                for (char letter = 'A'; letter <= 'Z'; letter++) {
                    string drive = letter + ":";
                    uint length = QueryDosDeviceW(drive, target, target.Length);
                    if (length == 0) continue;
                    int end = Array.IndexOf(target, '\0');
                    drives.Add(new KeyValuePair<string, string>(new string(target, 0, end < 0 ? (int)length : end), drive));
                }
            }
            foreach (var disk in drives) {
                if (byDisk.StartsWith(disk.Key + "\\", StringComparison.OrdinalIgnoreCase)) return disk.Value + byDisk.Substring(disk.Key.Length);
            }
            return null;
        }
    }
}
'@

$counterPaths = [ordered]@{
    cpu       = '\Process V2(*)\% Processor Time'
    private   = '\Process V2(*)\Private Bytes'
    ws        = '\Process V2(*)\Working Set'
    wsPrivate = '\Process V2(*)\Working Set - Private'
    threads   = '\Process V2(*)\Thread Count'
    handles   = '\Process V2(*)\Handle Count'
    ioRead    = '\Process V2(*)\IO Read Bytes/sec'
    ioWrite   = '\Process V2(*)\IO Write Bytes/sec'
    parent    = '\Process V2(*)\Creating Process ID'
    gpuUtil   = '\GPU Engine(*)\Utilization Percentage'
    gpuDed    = '\GPU Process Memory(*)\Dedicated Usage'
    gpuShared = '\GPU Process Memory(*)\Shared Usage'
    sysUtil   = '\Processor Information(_Total)\% Processor Utility'
    sysTime   = '\Processor Information(_Total)\% Processor Time'
    # The card's whole VRAM in use: it does not over-read per capture started, as a process's does.
    sysVram   = '\GPU Adapter Memory(*)\Dedicated Usage'
}
$groups = 'ui', 'recorder'
$gpuTypes = '3d', 'videoencode', 'videodecode', 'copy'
$ctxNames = @($Context | ForEach-Object { $_.ToLowerInvariant() })
$logical = [Environment]::ProcessorCount

try { (Get-Process -Id $PID).PriorityClass = 'BelowNormal' } catch {}

$started = Get-Date
$runDir = Join-Path $OutDir ('{0}-{1:yyyyMMdd-HHmm}' -f $Label, $started)
New-Item -ItemType Directory -Force $runDir | Out-Null

$targets = @{}    # pid -> @{ Name; Group; Start; Role }
$parentOf = @{}   # pid -> creating pid, from the last sample
$perPid = @{}     # pid -> running sums for the per-process table
$lastParent = $null

function Get-Val($dict, $inst) {
    $v = 0.0
    if ($dict.TryGetValue($inst, [ref]$v)) { $v } else { 0.0 }
}

function Test-Like($path, $patterns) {
    foreach ($w in $patterns) { if ($path -like $w) { return $true } }
    $false
}

function Update-Targets {
    $parentOf.Clear()
    if ($lastParent) {
        foreach ($e in $lastParent.GetEnumerator()) {
            $i = $e.Key.LastIndexOf(':')
            if ($i -ge 1) { $parentOf[[int]$e.Key.Substring($i + 1)] = [int]$e.Value }
        }
    }
    $found = @{}
    $live = @{}
    $excluded = @{}
    foreach ($p in Get-Process -ErrorAction SilentlyContinue) {
        $live[$p.Id] = $p
        # The game (-Context) is never measured as the app, nor reached as a descendant,
        # where its start time would be read: its counters are all that is read of it.
        if ($ctxNames -contains $p.ProcessName.ToLowerInvariant()) { $excluded[$p.Id] = $true; continue }
        # By process id, opening nothing: never $p.Path, which opens the process.
        $path = [Echo.ProcessPath]::Of($p.Id)
        if ($path -and (Test-Like $path $ExcludePattern)) { $excluded[$p.Id] = $true; continue }
        if (($NamePattern | Where-Object { $p.ProcessName -match $_ }) -or
            ($path -and (Test-Like $path $PathPattern))) { $found[$p.Id] = $p }
    }
    # Descendants living outside the path (a system webview, a helper) belong to the app too.
    do {
        $added = $false
        foreach ($id in @($parentOf.Keys)) {
            if ($found.ContainsKey($id) -or $excluded.ContainsKey($id) -or -not $live.ContainsKey($id)) { continue }
            $parent = $found[$parentOf[$id]]
            if (-not $parent) { continue }
            try {
                if ($live[$id].StartTime -ge $parent.StartTime) { $found[$id] = $live[$id]; $added = $true }
            } catch {}
        }
    } while ($added)

    $new = @($found.Keys | Where-Object { -not $targets.ContainsKey($_) })
    $roles = @{}
    if ($new.Count) {
        $filter = ($new | ForEach-Object { "ProcessId=$_" }) -join ' OR '
        foreach ($c in Get-CimInstance Win32_Process -Filter $filter -Property ProcessId, CommandLine -ErrorAction SilentlyContinue) {
            $role = 'main'
            if ($c.CommandLine -match '--type=([\w-]+)') { $role = $Matches[1] }
            if ($c.CommandLine -match '--utility-sub-type=[\w.]*?(\w+)(\s|$)') { $role = "$role ($($Matches[1]))" }
            $roles[[int]$c.ProcessId] = $role
        }
    }
    foreach ($id in $new) {
        $p = $found[$id]
        $start = $null; $cpu = $null
        try { $start = $p.StartTime; $cpu = $p.TotalProcessorTime.TotalSeconds } catch {}
        $targets[$id] = @{
            Name  = $p.ProcessName
            Group = if ($UiPattern -and $p.ProcessName -match $UiPattern) { 'ui' } else { 'recorder' }
            Start = $start
            Role  = if ($roles.ContainsKey($id)) { $roles[$id] } else { 'main' }
            Cpu0  = $cpu
            Seen0 = (Get-Date)
        }
    }
    foreach ($id in @($targets.Keys)) { if (-not $found.ContainsKey($id)) { $targets.Remove($id) } }
}

function New-Bucket {
    $b = @{ procs = 0; cpu = 0.0; private = 0.0; ws = 0.0; wsPrivate = 0.0; threads = 0.0; handles = 0.0
        ioRead = 0.0; ioWrite = 0.0; gpuDed = 0.0; gpuShared = 0.0; gpu = @{} }
    foreach ($t in $gpuTypes) { $b.gpu[$t] = 0.0 }
    $b
}

function Get-Stat($values) {
    $v = [double[]]@($values | Where-Object { $null -ne $_ })
    if ($v.Count -eq 0) { return $null }
    [Array]::Sort($v)
    $n = $v.Count
    $at = { param($q) $v[[math]::Min($n - 1, [math]::Max(0, [math]::Ceiling($q * $n) - 1))] }
    [ordered]@{
        mean   = [math]::Round(($v | Measure-Object -Average).Average, 2)
        median = [math]::Round((& $at 0.5), 2)
        p95    = [math]::Round((& $at 0.95), 2)
        max    = [math]::Round($v[$n - 1], 2)
        min    = [math]::Round($v[0], 2)
        n      = $n
    }
}

$rows = [System.Collections.Generic.List[object]]::new()
$failed = 0
$query = [Echo.PdhQuery]::new()
$unavailable = @(foreach ($k in $counterPaths.Keys) { if (-not $query.Add($k, $counterPaths[$k])) { $k } })
$null = $query.Collect()    # rate counters measure from this first reading
Update-Targets
Start-Sleep -Seconds 1

$sw = [Diagnostics.Stopwatch]::StartNew()
$nextRefresh = 15.0
$tick = 0

while ($sw.Elapsed.TotalSeconds -lt $Duration) {
    if ($sw.Elapsed.TotalSeconds -ge $nextRefresh) {
        Update-Targets
        $nextRefresh = $sw.Elapsed.TotalSeconds + 15
    }

    if ($query.Collect() -ne 0) { $failed++; Start-Sleep -Milliseconds 500; continue }
    $t = [math]::Round($sw.Elapsed.TotalSeconds, 2)
    $d = @{}; foreach ($k in $counterPaths.Keys) { $d[$k] = $query.Read($k) }
    $lastParent = $d.parent

    $g = @{}; foreach ($k in $groups) { $g[$k] = New-Bucket }
    $ctx = @{}; foreach ($n in $ctxNames) { $ctx[$n] = @{ cpu = 0.0; private = 0.0; gpu3d = 0.0; procs = 0 } }
    $ctxPid = @{}
    $instOf = @{}    # pid -> counter instance name, "name:pid"

    foreach ($inst in $d.cpu.Keys) {
        $i = $inst.LastIndexOf(':')
        if ($i -lt 1) { continue }
        $id = [int]$inst.Substring($i + 1)
        $instOf[$id] = $inst
        $c = $ctx[$inst.Substring(0, $i)]
        if ($c -and -not $targets.ContainsKey($id)) {
            $ctxPid[$id] = $inst.Substring(0, $i)
            $c.procs++
            $c.cpu += $d.cpu[$inst]
            $c.private += (Get-Val $d.private $inst) / 1MB
        }
    }
    $selfCpu = if ($instOf.ContainsKey($PID)) { $d.cpu[$instOf[$PID]] } else { $null }
    $sysCpuUtil = if ($d.sysUtil.Count) { Get-Val $d.sysUtil '_total' } else { $null }
    $sysCpuTime = if ($d.sysTime.Count) { Get-Val $d.sysTime '_total' } else { $null }

    foreach ($id in $targets.Keys) {
        $inst = $instOf[$id]
        if (-not $inst) { continue }
        $tg = $targets[$id]
        $b = $g[$tg.Group]
        $pp = $perPid[$id]
        if (-not $pp) {
            $pp = @{ Name = $tg.Name; Role = $tg.Role; Group = $tg.Group; n = 0; cpu = 0.0; cpuMax = 0.0; private = 0.0; wsPrivate = 0.0; gpuDed = 0.0; gpuEnc = 0.0; gpu3d = 0.0 }
            $perPid[$id] = $pp
        }
        $cpu = $d.cpu[$inst]
        $private = (Get-Val $d.private $inst) / 1MB
        $wsPrivate = (Get-Val $d.wsPrivate $inst) / 1MB
        $b.procs++
        $b.cpu += $cpu
        $b.private += $private
        $b.ws += (Get-Val $d.ws $inst) / 1MB
        $b.wsPrivate += $wsPrivate
        $b.threads += Get-Val $d.threads $inst
        $b.handles += Get-Val $d.handles $inst
        $b.ioRead += (Get-Val $d.ioRead $inst) / 1KB
        $b.ioWrite += (Get-Val $d.ioWrite $inst) / 1KB
        $pp.n++
        $pp.cpu += $cpu
        if ($cpu -gt $pp.cpuMax) { $pp.cpuMax = $cpu }
        $pp.private += $private
        $pp.wsPrivate += $wsPrivate
    }

    # GPU counters are keyed by pid alone. No instances at all means no data, not zero.
    $gpuSeen = $d.gpuUtil.Count -gt 0
    $engine = @{}
    foreach ($e in $d.gpuUtil.GetEnumerator()) {
        if ($e.Key -notmatch '^pid_(\d+)_(.+_engtype_(.+))$') { continue }
        $id = [int]$Matches[1]; $key = $Matches[2]; $type = $Matches[3]
        $val = $e.Value
        $engine[$key] = [double]$engine[$key] + $val
        $tg = $targets[$id]
        if ($tg) {
            if ($g[$tg.Group].gpu.ContainsKey($type)) { $g[$tg.Group].gpu[$type] += $val }
            $pp = $perPid[$id]
            if ($pp) { if ($type -eq 'videoencode') { $pp.gpuEnc += $val } elseif ($type -eq '3d') { $pp.gpu3d += $val } }
        }
        elseif ($type -eq '3d' -and $ctxPid.ContainsKey($id)) { $ctx[$ctxPid[$id]].gpu3d += $val }
    }
    foreach ($kind in 'gpuDed', 'gpuShared') {
        foreach ($e in $d[$kind].GetEnumerator()) {
            if ($e.Key -notmatch '^pid_(\d+)_') { continue }
            $id = [int]$Matches[1]
            $tg = $targets[$id]
            if (-not $tg) { continue }
            $g[$tg.Group][$kind] += $e.Value / 1MB
            if ($kind -eq 'gpuDed' -and $perPid[$id]) { $perPid[$id].gpuDed += $e.Value / 1MB }
        }
    }
    # A GPU has several engines of one type; the busiest is what Task Manager graphs.
    $sysGpu = @{}
    foreach ($key in $engine.Keys) {
        $type = $key.Substring($key.LastIndexOf('_engtype_') + 9)
        if ($engine[$key] -gt [double]$sysGpu[$type]) { $sysGpu[$type] = $engine[$key] }
    }

    $row = [ordered]@{ t = $t }
    $all = New-Bucket
    foreach ($k in $groups) {
        $b = $g[$k]
        foreach ($f in 'procs', 'cpu', 'private', 'ws', 'wsPrivate', 'threads', 'handles', 'ioRead', 'ioWrite', 'gpuDed', 'gpuShared') { $all[$f] += $b[$f] }
        foreach ($ty in $gpuTypes) { $all.gpu[$ty] += $b.gpu[$ty] }
    }
    $g['all'] = $all
    foreach ($k in $groups + 'all') {
        $b = $g[$k]
        $row["${k}_procs"] = $b.procs
        $row["${k}_cpu_core_pct"] = [math]::Round($b.cpu, 2)
        $row["${k}_private_mb"] = [math]::Round($b.private, 1)
        $row["${k}_ws_mb"] = [math]::Round($b.ws, 1)
        $row["${k}_ws_private_mb"] = [math]::Round($b.wsPrivate, 1)
        $row["${k}_threads"] = $b.threads
        $row["${k}_handles"] = $b.handles
        $row["${k}_io_read_kbs"] = [math]::Round($b.ioRead, 1)
        $row["${k}_io_write_kbs"] = [math]::Round($b.ioWrite, 1)
        foreach ($ty in $gpuTypes) { $row["${k}_gpu_${ty}_pct"] = if ($gpuSeen) { [math]::Round($b.gpu[$ty], 2) } else { $null } }
        $row["${k}_gpu_dedicated_mb"] = if ($gpuSeen) { [math]::Round($b.gpuDed, 1) } else { $null }
        $row["${k}_gpu_shared_mb"] = if ($gpuSeen) { [math]::Round($b.gpuShared, 1) } else { $null }
    }
    foreach ($n in $ctxNames) {
        $c = $ctx[$n]
        $on = $c.procs -gt 0
        $row["ctx_${n}_cpu_core_pct"] = if ($on) { [math]::Round($c.cpu, 2) } else { $null }
        $row["ctx_${n}_private_mb"] = if ($on) { [math]::Round($c.private, 1) } else { $null }
        $row["ctx_${n}_gpu_3d_pct"] = if ($on -and $gpuSeen) { [math]::Round($c.gpu3d, 2) } else { $null }
    }
    $row['sys_cpu_utility_pct'] = if ($null -ne $sysCpuUtil) { [math]::Round($sysCpuUtil, 2) } else { $null }
    $row['sys_cpu_time_pct'] = if ($null -ne $sysCpuTime) { [math]::Round($sysCpuTime, 2) } else { $null }
    $row['sys_gpu_3d_pct'] = if ($gpuSeen) { [math]::Round([double]$sysGpu['3d'], 2) } else { $null }
    $row['sys_gpu_videoencode_pct'] = if ($gpuSeen) { [math]::Round([double]$sysGpu['videoencode'], 2) } else { $null }
    # One instance per adapter; the card in use holds the most.
    $row['sys_gpu_dedicated_mb'] = if ($d.sysVram.Count) { [math]::Round(($d.sysVram.Values | Measure-Object -Maximum).Maximum / 1MB, 1) } else { $null }
    $row['sampler_cpu_core_pct'] = if ($null -ne $selfCpu) { [math]::Round($selfCpu, 2) } else { $null }
    $rows.Add([pscustomobject]$row)

    $tick++
    $wait = [int]($tick * 1000 - $sw.Elapsed.TotalMilliseconds)
    if ($wait -gt 0) { Start-Sleep -Milliseconds $wait }
}
$sw.Stop()
$query.Dispose()
$ended = Get-Date

if ($rows.Count -eq 0) { throw "no samples collected ($failed failed reads)" }

# Independent check: CPU seconds the OS charged to processes alive for the whole run.
$check = $null
$cpuDelta = 0.0; $wall = 0.0; $checked = 0
foreach ($id in $targets.Keys) {
    $tg = $targets[$id]
    if ($null -eq $tg.Cpu0) { continue }
    try {
        $p = Get-Process -Id $id -ErrorAction Stop
        if ($p.StartTime -ne $tg.Start) { continue }
        $cpuDelta += $p.TotalProcessorTime.TotalSeconds - $tg.Cpu0
        $wall = [math]::Max($wall, ((Get-Date) - $tg.Seen0).TotalSeconds)
        $checked++
    } catch {}
}
if ($checked -and $wall -gt 0) {
    $check = [ordered]@{
        processes_checked        = $checked
        cpu_seconds              = [math]::Round($cpuDelta, 1)
        wall_seconds             = [math]::Round($wall, 1)
        cpu_core_pct_from_os     = [math]::Round(100 * $cpuDelta / $wall, 2)
        cpu_core_pct_from_samples = [math]::Round(($rows | Measure-Object all_cpu_core_pct -Average).Average, 2)
    }
}

$stats = [ordered]@{}
foreach ($col in $rows[0].PSObject.Properties.Name) {
    if ($col -eq 't') { continue }
    $stats[$col] = Get-Stat ($rows | ForEach-Object { $_.$col })
}

$processes = foreach ($id in ($perPid.Keys | Sort-Object { -$perPid[$_].cpu })) {
    $pp = $perPid[$id]
    $n = [math]::Max(1, $pp.n)
    [ordered]@{
        name = $pp.Name; pid = $id; role = $pp.Role; group = $pp.Group; samples = $pp.n
        cpu_core_pct_mean = [math]::Round($pp.cpu / $n, 2); cpu_core_pct_max = [math]::Round($pp.cpuMax, 2)
        private_mb_mean = [math]::Round($pp.private / $n, 1); ws_private_mb_mean = [math]::Round($pp.wsPrivate / $n, 1)
        gpu_dedicated_mb_mean = [math]::Round($pp.gpuDed / $n, 1)
        gpu_videoencode_pct_mean = [math]::Round($pp.gpuEnc / $n, 2); gpu_3d_pct_mean = [math]::Round($pp.gpu3d / $n, 2)
    }
}

$cpuInfo = Get-CimInstance Win32_Processor | Select-Object -First 1
$gpuInfo = Get-CimInstance Win32_VideoController | Where-Object { $_.Name -notmatch 'Virtual|Basic|Remote' } | Select-Object -First 1
$osInfo = Get-CimInstance Win32_OperatingSystem
$summary = [ordered]@{
    label      = $Label
    started    = $started.ToString('s')
    ended      = $ended.ToString('s')
    seconds    = [math]::Round($sw.Elapsed.TotalSeconds, 1)
    samples    = $rows.Count
    failed_reads = $failed
    counters_unavailable = $unavailable
    machine   = [ordered]@{
        cpu = $cpuInfo.Name.Trim(); logical_processors = $logical
        ram_gb = [math]::Round((Get-CimInstance Win32_ComputerSystem).TotalPhysicalMemory / 1GB, 1)
        gpu = $gpuInfo.Name; gpu_driver = $gpuInfo.DriverVersion
        os = "$($osInfo.Caption) $($osInfo.Version)"
    }
    conditions = $Conditions
    measured   = [ordered]@{ paths = $PathPattern; names = $NamePattern; excluded = $ExcludePattern; ui = $UiPattern }
    cpu_check  = $check
    stats      = $stats
    processes  = @($processes)
}
$rows | Export-Csv (Join-Path $runDir 'samples.csv') -NoTypeInformation
$summary | ConvertTo-Json -Depth 6 | Set-Content (Join-Path $runDir 'summary.json')

# Markdown summary
$fmt = {
    param($col, $label, $scale = 1.0)
    $s = $stats[$col]
    if (-not $s) { return "| $label | no data | | | |" }
    '| {0} | {1} | {2} | {3} | {4} |' -f $label, [math]::Round($s.mean * $scale, 2), [math]::Round($s.median * $scale, 2), [math]::Round($s.p95 * $scale, 2), [math]::Round($s.max * $scale, 2)
}
$md = [System.Collections.Generic.List[string]]::new()
$md.Add("# $Label benchmark, $($started.ToString('yyyy-MM-dd HH:mm'))")
$md.Add('')
$md.Add("$($rows.Count) samples over $([int]$sw.Elapsed.TotalSeconds) s. $($summary.machine.cpu) ($logical logical), $($summary.machine.ram_gb) GB, $($summary.machine.gpu) (driver $($summary.machine.gpu_driver)), $($summary.machine.os).")
$md.Add('')
$sel = @()
if ($PathPattern.Count) { $sel += 'paths like ' + (($PathPattern | ForEach-Object { "``$_``" }) -join ', ') }
if ($NamePattern.Count) { $sel += 'names matching ' + (($NamePattern | ForEach-Object { "``$_``" }) -join ', ') }
$line = "Measured: processes with $($sel -join ' or '), and their descendants"
if ($ExcludePattern.Count) { $line += ', except paths like ' + (($ExcludePattern | ForEach-Object { "``$_``" }) -join ', ') }
if ($UiPattern) { $line += "; UI is names matching ``$UiPattern``" }
$md.Add("$line.")
if ($Conditions.Count) {
    $md.Add('')
    $md.Add('## Conditions')
    $md.Add('')
    foreach ($k in ($Conditions.Keys | Sort-Object)) { $md.Add("- ${k}: $($Conditions[$k])") }
}
$titles = @{ all = 'Whole app'; recorder = 'Recorder (background cost)'; ui = 'UI' }
foreach ($k in 'all', 'recorder', 'ui') {
    if (-not $stats["${k}_procs"] -or $stats["${k}_procs"].max -eq 0) { continue }
    $md.Add('')
    $md.Add("## $($titles[$k])")
    $md.Add('')
    $md.Add('| Metric | mean | median | p95 | max |')
    $md.Add('| --- | --- | --- | --- | --- |')
    $md.Add((& $fmt "${k}_procs" 'Processes'))
    $md.Add((& $fmt "${k}_cpu_core_pct" 'CPU, % of one core'))
    $md.Add((& $fmt "${k}_cpu_core_pct" "CPU, % of all $logical logical" (1.0 / $logical)))
    $md.Add((& $fmt "${k}_private_mb" 'Private bytes, MB'))
    $md.Add((& $fmt "${k}_ws_private_mb" 'Private working set, MB'))
    $md.Add((& $fmt "${k}_ws_mb" 'Working set (shared pages counted per process), MB'))
    $md.Add((& $fmt "${k}_threads" 'Threads'))
    $md.Add((& $fmt "${k}_handles" 'Handles'))
    $md.Add((& $fmt "${k}_io_read_kbs" 'Disk read, KB/s'))
    $md.Add((& $fmt "${k}_io_write_kbs" 'Disk write, KB/s'))
    $md.Add((& $fmt "${k}_gpu_3d_pct" 'GPU 3D, % (summed over engines)'))
    $md.Add((& $fmt "${k}_gpu_videoencode_pct" 'GPU video encode, % (summed over engines)'))
    $md.Add((& $fmt "${k}_gpu_videodecode_pct" 'GPU video decode, %'))
    $md.Add((& $fmt "${k}_gpu_copy_pct" 'GPU copy, %'))
    $md.Add((& $fmt "${k}_gpu_dedicated_mb" 'GPU dedicated memory, MB'))
    $md.Add((& $fmt "${k}_gpu_shared_mb" 'GPU shared memory, MB'))
}
$md.Add('')
$md.Add('## Load during the run')
$md.Add('')
$md.Add('| Metric | mean | median | p95 | max |')
$md.Add('| --- | --- | --- | --- | --- |')
foreach ($n in $ctxNames) {
    $md.Add((& $fmt "ctx_${n}_cpu_core_pct" "$n CPU, % of all $logical logical" (1.0 / $logical)))
    $md.Add((& $fmt "ctx_${n}_gpu_3d_pct" "$n GPU 3D, %"))
    $md.Add((& $fmt "ctx_${n}_private_mb" "$n private bytes, MB"))
}
$md.Add((& $fmt 'sys_cpu_time_pct' 'System CPU time, %'))
$md.Add((& $fmt 'sys_cpu_utility_pct' 'System CPU utility, % (Task Manager figure, uncapped)'))
$md.Add((& $fmt 'sys_gpu_3d_pct' 'System GPU 3D, busiest engine, %'))
$md.Add((& $fmt 'sys_gpu_videoencode_pct' 'System GPU video encode, busiest engine, %'))
$md.Add((& $fmt 'sys_gpu_dedicated_mb' 'System GPU dedicated memory (whole card), MB'))
$md.Add((& $fmt 'sampler_cpu_core_pct' 'This sampler, % of one core'))
$md.Add('')
$md.Add('## Per process (means)')
$md.Add('')
$md.Add('| Process | Role | Group | CPU % core | CPU max | Private MB | Private WS MB | GPU mem MB | GPU enc % | GPU 3D % |')
$md.Add('| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |')
foreach ($p in $processes) {
    $md.Add("| $($p.name) ($($p.pid)) | $($p.role) | $($p.group) | $($p.cpu_core_pct_mean) | $($p.cpu_core_pct_max) | $($p.private_mb_mean) | $($p.ws_private_mb_mean) | $($p.gpu_dedicated_mb_mean) | $($p.gpu_videoencode_pct_mean) | $($p.gpu_3d_pct_mean) |")
}
if ($check) {
    $md.Add('')
    $md.Add("CPU check: the OS charged $($check.cpu_seconds) CPU-seconds over $($check.wall_seconds) s to the $($check.processes_checked) processes alive throughout, $($check.cpu_core_pct_from_os)% of one core; the samples average $($check.cpu_core_pct_from_samples)%.")
}
if ($failed) { $md.Add(''); $md.Add("$failed counter reads failed and were skipped.") }
if ($unavailable.Count) { $md.Add(''); $md.Add("Counters this machine does not expose: $($unavailable -join ', ').") }
$md | Set-Content (Join-Path $runDir 'summary.md')

$md -join "`n"
"`nresults: $runDir"
