# Windows 10/11 x64. This only installs the generic models, never a person's voice.
[CmdletBinding()]
param(
    [string]$Destination,
    [string]$OfflineSource
)
$ErrorActionPreference = 'Stop'
if (!$Destination) {
    $Destination = if ($env:SPEAKY_CONFIG_DIR) { $env:SPEAKY_CONFIG_DIR } else {
        Join-Path ([Environment]::GetFolderPath('ApplicationData')) 'speaky/gpui'
    }
}
$pack = 'sherpa-onnx-kws-zipformer-zh-en-3M-2025-12-20'
$voice = '3dspeaker_speech_campplus_sv_zh-cn_16k-common.onnx'
$repo = 'https://github.com/k2-fsa/sherpa-onnx/releases/download'
$work = Join-Path ([IO.Path]::GetTempPath()) ([Guid]::NewGuid().ToString())
[void][IO.Directory]::CreateDirectory($work)
function Get-CheckedModel([string]$Category, [string]$FileName, [string]$Sha256) {
    $path = Join-Path $work $FileName
    if ($OfflineSource) {
        Copy-Item -LiteralPath (Join-Path $OfflineSource $FileName) -Destination $path
    } else {
        Write-Host "Downloading $FileName"
        $url = "$repo/$Category/$FileName"
        $curl = Get-Command curl -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
        if ($curl) {
            & $curl.Source --fail --silent --show-error --location --connect-timeout 15 --max-time 80 --retry 1 --output $path $url
            if ($LASTEXITCODE) { throw "Unable to download $FileName" }
        } else {
            $ProgressPreference = 'SilentlyContinue'
            Invoke-WebRequest -UseBasicParsing -Uri $url -OutFile $path -TimeoutSec 120
        }
    }
    if ((Get-FileHash -Algorithm SHA256 -LiteralPath $path).Hash -ne $Sha256) {
        throw "Model checksum mismatch: $FileName"
    }
    Write-Host "Verified $FileName"
    return $path
}
try {
    $archive = Get-CheckedModel 'kws-models' "$pack.tar.bz2" '68447f4fbc67e70eee3a93961f36e81e98f47aef73ce7e7ca00885c6cd3616a6'
    $speaker = Get-CheckedModel 'speaker-recongition-models' $voice 'e6af4d4c444f3dab01d991bb9b7d5af98eb979e329f6c8880a19d5553561ed25'
    Write-Host 'Extracting the keyword spotter'
    # A drive letter in an archive argument can be taken as a remote host by GNU tar.
    Push-Location -LiteralPath $work
    try {
        & tar -xjf (Split-Path -Leaf $archive)
        if ($LASTEXITCODE -ne 0) { throw 'Unable to unpack the keyword spotter' }
    } finally { Pop-Location }
    $source = Join-Path $work $pack
    $kws = Join-Path $Destination 'wake/zh-en-3M'
    $profile = Join-Path $Destination 'speaker'
    [void][IO.Directory]::CreateDirectory($kws)
    [void][IO.Directory]::CreateDirectory($profile)
    foreach ($component in @('encoder','decoder','joiner')) {
        $suffix = if ($component -eq 'decoder') { '.onnx' } else { '.int8.onnx' }
        $file = "$component-epoch-13-avg-2-chunk-8-left-64$suffix"
        Copy-Item -LiteralPath (Join-Path $source $file) -Destination (Join-Path $kws "$component.onnx") -Force
    }
    Copy-Item -LiteralPath (Join-Path $source 'tokens.txt') -Destination $kws -Force
    Copy-Item -LiteralPath $speaker -Destination (Join-Path $profile 'campplus.onnx') -Force
    Write-Output "Installed offline keyword and speaker models at $Destination"
} finally {
    Remove-Item -LiteralPath $work -Recurse -Force
}
