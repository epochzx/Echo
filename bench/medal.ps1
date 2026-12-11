#requires -Version 7
<#
Baseline run against Medal. Records Medal's version and capture settings as the run's
conditions, then hands over to bench.ps1. Start it while Medal is buffering a game.

  .\medal.ps1 -Game bf6
#>
param(
    # Process name of the game being captured, recorded as load context.
    [string]$Game = '',
    [int]$Duration = 300,
    # What Medal was doing, as intended by whoever started the run. Not detected.
    [string]$State = 'buffering in the background'
)

$local = Join-Path $env:LOCALAPPDATA 'Medal'
$roaming = Join-Path $env:APPDATA 'Medal'
$sizeMb = { param($dir) [math]::Round((Get-ChildItem $dir -Recurse -File -Force -ErrorAction SilentlyContinue | Measure-Object Length -Sum).Sum / 1MB) }

# settings.json also holds account data; only the capture keys named here are read out.
$rec = (Get-Content (Join-Path $roaming 'store\settings.json') -Raw | ConvertFrom-Json).recorder
$recorderDir = Get-ChildItem $local -Directory -Filter 'recorder-*' | Where-Object Name -match '^recorder-\d' | Sort-Object LastWriteTime | Select-Object -Last 1

$conditions = @{
    'app version'        = (Get-Item (Join-Path $local 'current\Medal.exe')).VersionInfo.ProductVersion
    'recorder version'   = $recorderDir.Name -replace '^recorder-'
    'resolution'         = $rec.quality.resolution
    'fps'                = "$($rec.quality.fps) $($rec.quality.fpsMode)"
    'bitrate'            = $rec.quality.bitrate
    'encoder'            = "$($rec.encoder), $($rec.settings.selectedCodec), $($rec.settings.selectedGPU)"
    'audio'              = "$($rec.audioMode.type), mic $(if ($rec.micInputEnabled) { 'on' } else { 'off' })"
    'overlay'            = if ($rec.video.overlay.videoOverlayEnabled) { 'on' } else { 'off' }
    'program files, MB'  = & $sizeMb $local
    'data and cache, MB' = & $sizeMb $roaming
    'clip length, s'     = if ("$($rec.triggerHotkeys.action)" -match 'clip;length=(\d+)') { $Matches[1] } else { 'not found' }
    'state (intended)'   = $State
}
if ($Game) { $conditions['game'] = $Game }

$ctx = if ($Game) { @($Game) } else { @() }
& (Join-Path $PSScriptRoot 'bench.ps1') -Label medal -PathPattern '*\AppData\Local\Medal\*' -UiPattern '^Medal$' -Context $ctx -Duration $Duration -Conditions $conditions
