# Puts the ffmpeg.exe built here through everything Echo's viewer asks of one, with the
# words the viewer says (crates/viewer/src/compress.rs, mutes.rs, trim.rs): a clip
# compressed, cropped and sampled for its estimate, its sound mixed into it and saved
# apart, as H.264 and as H.265. The clips are test patterns, made and read back by a full
# ffmpeg, which the slim one cannot do for itself.
#
# ⚠️ A runner has no graphics card. For the card makers' encoders this only checks that
# each is there and takes the viewer's words: it must fail for want of the card, never
# for a word or an encoder it does not know.

param(
    # The ffmpeg.exe built here.
    [Parameter(Mandatory)] [string] $Slim,
    # The folder of a full build's ffmpeg.exe and ffprobe.exe.
    [Parameter(Mandatory)] [string] $Full
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$slim = (Resolve-Path $Slim).Path
$ffmpeg = (Resolve-Path (Join-Path $Full 'ffmpeg.exe')).Path
$ffprobe = (Resolve-Path (Join-Path $Full 'ffprobe.exe')).Path
# A folder with a space and a letter outside ASCII in its name, as a clip folder may have.
$scratch = Join-Path ([IO.Path]::GetTempPath()) ("echo ffmpeg check " + [char]0xE9)
Remove-Item $scratch -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force $scratch | Out-Null
$said = Join-Path $scratch 'said.txt'

# Runs the slim ffmpeg with `$Words`: how it ended, what it wrote out and what it said.
function Invoke-Slim([string[]] $Words) {
    $out = & $slim @Words 2> $said
    $code = $LASTEXITCODE
    $err = if (Test-Path $said) { Get-Content $said -Raw } else { '' }
    [pscustomobject]@{ Code = $code; Out = ($out -join "`n"); Err = "$err".Trim() }
}

# As `Invoke-Slim`, for a call that has to work.
function Invoke-Sure([string] $What, [string[]] $Words) {
    $ran = Invoke-Slim $Words
    if ($ran.Code -ne 0) { throw "$What failed ($($ran.Code)): $($ran.Err)" }
    $ran
}

# What a file holds, read by the full build.
function Read-Clip([string] $File) {
    $json = & $ffprobe -v error -count_packets -show_entries `
        'stream=codec_type,codec_name,codec_tag_string,width,height,nb_read_packets,has_b_frames,sample_rate,channels:format=duration' `
        -of json $File
    if ($LASTEXITCODE) { throw "ffprobe could not read $File" }
    $read = ($json -join "`n") | ConvertFrom-Json
    $keys = @(& $ffprobe -v error -select_streams v:0 -show_entries packet=flags -of csv=p=0 $File |
            Where-Object { $_ -like 'K*' }).Count
    [pscustomobject]@{
        Picture  = @($read.streams | Where-Object codec_type -eq 'video')
        Sounds   = @($read.streams | Where-Object codec_type -eq 'audio')
        Length   = [double] $read.format.duration
        Keyframes = $keys
    }
}

function Assert-That([bool] $Holds, [string] $What) {
    if (-not $Holds) { throw "Not so: $What" }
}

# A test pattern the way the recorder writes a clip: a keyframe a second, no frame
# predicted from a later one, a frame missing in every seven, and three sound tracks,
# each a tone of its own.
function New-Pattern([string] $Kind, [string] $Into) {
    $picture = if ($Kind -eq 'h265') {
        '-c:v', 'libx265', '-preset', 'ultrafast', '-x265-params',
        'qp=14:bframes=0:keyint=60:min-keyint=60:log-level=error', '-tag:v', 'hvc1'
    } else {
        '-c:v', 'libx264', '-preset', 'ultrafast', '-qp', '14', '-bf', '0', '-g', '60'
    }
    $words = @(
        '-hide_banner', '-loglevel', 'error', '-y',
        '-f', 'lavfi', '-i', "testsrc2=s=1280x720:r=60:d=8,noise=alls=10:allf=t,select='not(eq(mod(n\,7)\,3))'",
        '-f', 'lavfi', '-i', 'sine=f=300:r=48000:d=8',
        '-f', 'lavfi', '-i', 'sine=f=1000:r=48000:d=8',
        '-f', 'lavfi', '-i', 'sine=f=2500:r=48000:d=8',
        '-map', '0:v', '-map', '1:a', '-map', '2:a', '-map', '3:a', '-t', '8',
        '-fps_mode', 'passthrough', '-pix_fmt', 'yuv420p'
    ) + $picture + @('-c:a', 'aac', '-b:a', '96k', '-ac', '2', '-video_track_timescale', '60000', '-f', 'mp4', $Into)
    & $ffmpeg @words
    if ($LASTEXITCODE) { throw "The full ffmpeg did not make the $Kind pattern." }
}

# How an encoder is asked for, as `compress::encoder` and `compress::level` ask.
function Get-Encoder([string] $Kind, [string] $With) {
    $h265 = $Kind -eq 'h265'
    switch ($With) {
        'processor' {
            if ($h265) { '-c:v', 'libx265', '-preset', 'medium', '-x265-params', 'log-level=error', '-crf', '26' }
            else { '-c:v', 'libx264', '-preset', 'medium', '-crf', '24' }
        }
        'nvidia' {
            '-c:v', ($h265 ? 'hevc_nvenc' : 'h264_nvenc'), '-preset', 'p7', '-tune', 'hq', '-rc', 'vbr', '-b:v', '0',
            '-rc-lookahead', '32', '-spatial-aq', '1', '-temporal-aq', '1',
            '-maxrate', '100000k', '-bufsize', '100000k', '-cq', '30'
        }
        'amd' {
            '-c:v', ($h265 ? 'hevc_amf' : 'h264_amf'), '-usage', 'transcoding', '-quality', 'quality', '-rc', 'cqp',
            '-qp_i', '30', '-qp_p', '30'
        }
        'intel' {
            '-c:v', ($h265 ? 'hevc_qsv' : 'h264_qsv'), '-preset', 'veryslow', '-global_quality', '30'
        }
    }
}

# What the viewer tells ffmpeg to compress a clip, crop it (`$Filter`) or sample it
# (`$Windows`): `compress::arguments_with`.
function Get-Compress([string] $Clip, [string] $Into, [string] $Kind, [string] $With, [string] $Filter, [int[]] $Windows) {
    $words = @('-hide_banner', '-nostdin', '-y', '-loglevel', 'error', '-nostats', '-progress', 'pipe:1')
    if (-not $Windows) {
        $words += '-i', $Clip, '-map', '0:v:0', '-map', '0:a?', '-c:a', 'copy', '-enc_time_base:v', 'demux'
        if ($Filter) { $words += '-vf', $Filter }
    } else {
        $joined = ''
        for ($at = 0; $at -lt $Windows.Count; $at++) {
            $words += '-ss', "$($Windows[$at])", '-t', '1', '-i', $Clip
            $joined += "[${at}:v:0]"
        }
        $joined += "concat=n=$($Windows.Count):v=1:a=0[sample]"
        $words += '-filter_complex', $joined, '-map', '[sample]', '-an'
    }
    $layout = if ($With -eq 'intel') { 'nv12' } else { 'yuv420p' }
    $whole = if ($With -in 'amd', 'intel') { '-forced_idr' } else { '-forced-idr' }
    $words += '-fps_mode', 'passthrough', '-pix_fmt', $layout
    $words += '-force_key_frames', 'expr:gte(t,n_forced*1)', $whole, '1', '-bf', '0'
    $words += Get-Encoder $Kind $With
    if ($Kind -eq 'h265') { $words += '-tag:v', 'hvc1' }
    $words + @('-movflags', '+faststart', '-f', 'mp4', $Into)
}

# What the viewer tells ffmpeg to put one more sound track first in a clip, a mix of
# `$Sounds` or silence: `mutes::arguments`.
function Get-Mix([string] $Clip, [string] $Into, [string] $Kind, [int[]] $Sounds) {
    $filter = if ($Sounds) {
        (($Sounds | ForEach-Object { "[0:a:$_]" }) -join '') + "amix=inputs=$($Sounds.Count):normalize=0:duration=longest[first]"
    } else {
        'anullsrc=r=48000:cl=stereo,atrim=duration=8.000[first]'
    }
    $words = @(
        '-hide_banner', '-nostdin', '-y', '-loglevel', 'error', '-nostats', '-progress', 'pipe:1',
        '-fflags', '+igndts', '-i', $Clip, '-filter_complex', $filter,
        '-map', '0:v:0', '-map', '[first]', '-map', '0:a', '-c', 'copy',
        '-c:a:0', 'aac', '-b:a:0', '192k', '-ar:a:0', '48000', '-ac:a:0', '2', '-movie_timescale', '48000'
    )
    if ($Kind -eq 'h265') { $words += '-tag:v', 'hvc1' }
    $words + @('-f', 'mp4', $Into)
}

$summary = [Collections.Generic.List[string]]::new()
$summary.Add("### ffmpeg check on $((Get-CimInstance Win32_OperatingSystem).Caption)")
$summary.Add('')

# --- It is there, with what the viewer asks for ---------------------------------------

$version = (& $slim -hide_banner -version)[0]
Assert-That ($LASTEXITCODE -eq 0) 'the slim ffmpeg starts'
$encoders = & $slim -hide_banner -encoders
foreach ($needed in 'libx264', 'libx265', 'h264_nvenc', 'hevc_nvenc', 'h264_amf', 'hevc_amf', 'h264_qsv', 'hevc_qsv', 'aac') {
    Assert-That ([bool] ($encoders -match " $needed ")) "it has the $needed encoder"
}
$summary.Add("- $version")
$summary.Add("- $([math]::Round((Get-Item $slim).Length / 1MB, 2)) MB, against $([math]::Round((Get-Item $ffmpeg).Length / 1MB, 2)) MB for the full build")

# --- Every call the viewer makes, by the Processor -------------------------------------

foreach ($kind in 'h264', 'h265') {
    $codec = $kind -eq 'h265' ? 'hevc' : 'h264'
    $clip = Join-Path $scratch "$kind clip.mp4"
    New-Pattern $kind $clip
    $was = Read-Clip $clip
    Assert-That ($was.Sounds.Count -eq 3) "the $kind pattern has three sound tracks"
    $frames = [int] $was.Picture[0].nb_read_packets

    # Compress: the same frames, the same sound, a keyframe a second, nothing out of turn.
    $into = Join-Path $scratch "$kind compressed.mp4"
    $ran = Invoke-Sure "compressing $kind" (Get-Compress $clip $into $kind 'processor' '' @())
    Assert-That ($ran.Out -match 'progress=end') "compressing $kind says how far along it is"
    $now = Read-Clip $into
    Assert-That ($now.Picture[0].codec_name -eq $codec) "compressed $kind is still $codec"
    Assert-That ([int] $now.Picture[0].nb_read_packets -eq $frames) "compressed $kind keeps its $frames frames"
    Assert-That ($now.Picture[0].width -eq 1280 -and $now.Picture[0].height -eq 720) "compressed $kind keeps its size"
    Assert-That ([int] $now.Picture[0].has_b_frames -eq 0) "compressed $kind has no frame predicted from a later one"
    Assert-That ($now.Keyframes -ge 8) "compressed $kind has a keyframe a second ($($now.Keyframes))"
    Assert-That ($now.Sounds.Count -eq 3) "compressed $kind keeps its three sound tracks"
    if ($kind -eq 'h265') { Assert-That ($now.Picture[0].codec_tag_string -eq 'hvc1') 'compressed h265 is named hvc1' }
    Assert-That ((Get-Item $into).Length -lt (Get-Item $clip).Length) "compressed $kind is smaller"

    # Crop.
    $into = Join-Path $scratch "$kind cropped.mp4"
    $null = Invoke-Sure "cropping $kind" (Get-Compress $clip $into $kind 'processor' 'crop=640:360:320:180' @())
    $now = Read-Clip $into
    Assert-That ($now.Picture[0].width -eq 640 -and $now.Picture[0].height -eq 360) "cropped $kind is 640 by 360"
    Assert-That ([int] $now.Picture[0].nb_read_packets -eq $frames) "cropped $kind keeps its frames"
    Assert-That ($now.Sounds.Count -eq 3) "cropped $kind keeps its sound"

    # The estimate: three seconds of it, joined, with no sound.
    $into = Join-Path $scratch "$kind sample.mp4"
    $null = Invoke-Sure "sampling $kind" (Get-Compress $clip $into $kind 'processor' '' @(0, 3, 6))
    $now = Read-Clip $into
    Assert-That ($now.Sounds.Count -eq 0) "the $kind sample has no sound"
    Assert-That ($now.Length -gt 2.5 -and $now.Length -lt 3.5) "the $kind sample is three seconds ($($now.Length))"

    # Muting: a mix of two tracks put first, then silence put first; the picture copied.
    foreach ($sounds in @(1, 2), @()) {
        $into = Join-Path $scratch "$kind mixed $($sounds.Count).mp4"
        $ran = Invoke-Sure "mixing $($sounds.Count) sounds into $kind" (Get-Mix $clip $into $kind $sounds)
        Assert-That ($ran.Out -match 'progress=end') "mixing into $kind says how far along it is"
        $now = Read-Clip $into
        Assert-That ($now.Sounds.Count -eq 4) "mixed $kind has one more sound track"
        Assert-That ($now.Sounds[0].codec_name -eq 'aac' -and [int] $now.Sounds[0].sample_rate -eq 48000 -and [int] $now.Sounds[0].channels -eq 2) "mixed $kind's first track is stereo AAC at 48 kHz"
        Assert-That ([int] $now.Picture[0].nb_read_packets -eq $frames) "mixed $kind keeps its frames"
        Assert-That ($now.Length -gt 7.5 -and $now.Length -lt 8.5) "mixed $kind is as long ($($now.Length))"
    }

    # Save audio: two tracks mixed, from one second in for four: `trim::save_sounds`.
    $into = Join-Path $scratch "$kind sound.m4a"
    $null = Invoke-Sure "saving $kind's sound" @(
        '-hide_banner', '-loglevel', 'error', '-nostdin', '-y', '-ss', '1.000', '-i', $clip, '-t', '4.000',
        '-filter_complex', '[0:a:0][0:a:1]amix=inputs=2:normalize=0:duration=longest[mixed]', '-map', '[mixed]',
        '-c:a', 'aac', '-b:a', '192k', '-f', 'ipod', $into)
    $now = Read-Clip $into
    Assert-That ($now.Picture.Count -eq 0 -and $now.Sounds.Count -eq 1) "$kind's saved sound is one sound track"
    Assert-That ($now.Length -gt 3.8 -and $now.Length -lt 4.2) "$kind's saved sound is four seconds ($($now.Length))"

    $summary.Add("- $($kind): compress, crop, estimate, both mutes and Save audio pass")
}

# --- The card makers' encoders take the viewer's words ----------------------------------

$unknown = 'Unknown encoder|Unrecognized option|Option not found|Unable to parse option value|Error setting option|Undefined constant|No such filter|Invalid encoder type'
# What each says when the PC has no card of its maker's: its driver's DLL is not there.
$absent = @{
    nvidia = 'Cannot load nvEncodeAPI64\.dll|Cannot load nvcuda\.dll|No capable devices found'
    amd    = 'amfrt64\.dll failed to open'
    intel  = 'Error creating a MFX session|Error initializing an internal MFX session'
}
foreach ($with in 'nvidia', 'amd', 'intel') {
    foreach ($kind in 'h264', 'h265') {
        $clip = Join-Path $scratch "$kind clip.mp4"
        $into = Join-Path $scratch "$kind by $with.mp4"
        $ran = Invoke-Slim (Get-Compress $clip $into $kind $with '' @())
        Write-Host "$with $kind ended $($ran.Code): $($ran.Err)"
        $first = "$($ran.Err -split "`n" | Where-Object { $_.Trim() } | Select-Object -First 1)".Trim()
        if ($ran.Err -match $unknown) { throw "$with's $kind encoder does not take the viewer's words: $($ran.Err)" }
        if ($ran.Code -eq 0) {
            $now = Read-Clip $into
            Assert-That ([int] $now.Picture[0].has_b_frames -eq 0 -and $now.Keyframes -ge 8) "$with's $kind has a keyframe a second and no frame out of turn"
            $summary.Add("- $with $($kind): encoded here")
        } elseif ($ran.Err -match $absent[$with]) {
            $summary.Add("- $with $($kind): no such card here, as expected (``$first``)")
        } else {
            throw "$with's $kind encoder failed some other way than for want of the card: $($ran.Err)"
        }
    }
}

# --- The Processor encoder beside the full build's --------------------------------------

$summary.Add('')
$summary.Add('| Processor encoder | Slim: seconds | Slim: MB | Full: seconds | Full: MB |')
$summary.Add('| --- | --- | --- | --- | --- |')
foreach ($kind in 'h264', 'h265') {
    $clip = Join-Path $scratch "$kind clip.mp4"
    $row = "| $kind |"
    foreach ($program in $slim, $ffmpeg) {
        $into = Join-Path $scratch "$kind timed.mp4"
        $words = Get-Compress $clip $into $kind 'processor' '' @()
        $took = Measure-Command { $null = & $program @words 2> $said }
        if ($LASTEXITCODE) { throw "The timed $kind run failed." }
        $row += " $([math]::Round($took.TotalSeconds, 1)) | $([math]::Round((Get-Item $into).Length / 1MB, 2)) |"
    }
    $summary.Add($row)
}

Remove-Item $scratch -Recurse -Force
$summary | ForEach-Object { Write-Host $_ }
if ($env:GITHUB_STEP_SUMMARY) { $summary | Add-Content $env:GITHUB_STEP_SUMMARY }
