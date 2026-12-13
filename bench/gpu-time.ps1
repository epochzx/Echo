<#
.SYNOPSIS
    What a recording costs the GPU: runs the recorder's ignored test
    what_a_recording_costs_the_gpu and reads the GPU time Windows charges it, by engine.

.DESCRIPTION
    \GPU Engine(pid_<id>_*)\Running Time is each engine's busy time, added up, in 100 ns
    units: read before and after, it is the GPU time the process took, not a sample of
    a percentage. Printed as milliseconds a second, which is tenths of a percent, summed
    over the engines of a type (the card here has two video encode engines).

.PARAMETER Picture
    Empty for the main display, without sound. 'moving', 'still' or a frame rate for
    made-up 1440p pictures through the frame feed, the converter and the encoder.

.PARAMETER Height
    For made-up pictures, the lines they are scaled down to on the way to the encoder.
#>
param(
    [string]$Picture = '',
    [int]$Height = 0,
    [int]$Seconds = 20,
    [int]$Settle = 8
)

$root = Split-Path $PSScriptRoot
$built = cargo test --release -p echo-recorder --no-run --message-format=json --manifest-path "$root\Cargo.toml" 2>$null |
    ForEach-Object { $_ | ConvertFrom-Json } |
    Where-Object { $_.reason -eq 'compiler-artifact' -and $_.executable -and $_.profile.test }
$exe = ($built | Select-Object -Last 1).executable
if (-not $exe) { throw 'the recorder tests did not build' }

function Read-Engines([int]$id) {
    $by = @{}
    $samples = (Get-Counter "\GPU Engine(pid_${id}_*)\Running Time" -ErrorAction SilentlyContinue).CounterSamples
    foreach ($s in $samples) {
        $type = ($s.InstanceName -split 'engtype_')[1]
        $by[$type] = [double]$by[$type] + $s.RawValue
    }
    $by
}

$env:ECHO_TEST_SECONDS = $Seconds + $Settle
if ($Picture) { $env:ECHO_TEST_PICTURE = $Picture } else { Remove-Item env:ECHO_TEST_PICTURE -ErrorAction SilentlyContinue }
if ($Height) { $env:ECHO_TEST_HEIGHT = $Height } else { Remove-Item env:ECHO_TEST_HEIGHT -ErrorAction SilentlyContinue }
$log = New-TemporaryFile
$test = Start-Process $exe -ArgumentList 'what_a_recording_costs_the_gpu', '--ignored', '--nocapture' `
    -RedirectStandardOutput $log -NoNewWindow -PassThru
try {
    # The test waits 5 s before it starts; the rest lets the encoder settle.
    Start-Sleep -Seconds $Settle
    $before = Read-Engines $test.Id
    $from = Get-Date
    Start-Sleep -Seconds $Seconds
    $after = Read-Engines $test.Id
    $span = ((Get-Date) - $from).TotalSeconds
    $test.WaitForExit()
    Get-Content $log | Select-String 'recording |frames'
    'GPU ms a second over {0:N1} s:' -f $span
    foreach ($type in $after.Keys | Sort-Object) {
        $ms = ($after[$type] - [double]$before[$type]) / 10000 / $span
        if ($ms -gt 0.005) { '  {0,-12} {1,7:N2}' -f $type, $ms }
    }
} finally {
    if (-not $test.HasExited) { $test.Kill() }
    Remove-Item $log
    Remove-Item env:ECHO_TEST_SECONDS, env:ECHO_TEST_PICTURE, env:ECHO_TEST_HEIGHT -ErrorAction SilentlyContinue
}
