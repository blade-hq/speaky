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
function Expand-KeywordModel([string]$Archive, [string[]]$Members) {
    # Only fixed ASCII archive/member names are passed to tar. Use a working
    # directory so drive letters, spaces and Unicode paths stay out of argv.
    $tar = if ([Environment]::SystemDirectory) {
        Join-Path ([Environment]::SystemDirectory) 'tar.exe'
    }
    if (!$tar -or !(Test-Path -LiteralPath $tar -PathType Leaf)) {
        $tar = (Get-Command tar -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1).Source
    }
    if ($tar) {
        Write-Host "Extracting selected keyword files with $tar"
        $process = New-Object System.Diagnostics.Process
        try {
            $process.StartInfo.FileName = $tar
            $process.StartInfo.WorkingDirectory = $work
            $process.StartInfo.Arguments = (@('-xf', (Split-Path -Leaf $Archive)) + $Members) -join ' '
            $process.StartInfo.UseShellExecute = $false
            $process.StartInfo.RedirectStandardInput = $true
            $process.StartInfo.CreateNoWindow = $true
            [void]$process.Start()
            $process.StandardInput.Close()
            if (!$process.WaitForExit(30000)) {
                $process.Kill()
                [void]$process.WaitForExit(5000)
                Write-Warning 'tar timed out'
            } elseif ($process.ExitCode -eq 0) {
                return
            }
        } catch {
            Write-Warning "Unable to use tar: $_"
        } finally {
            $process.Dispose()
        }
    }
    # Some Windows tar builds stall on bzip2. Do not launch a Store shortcut.
    $python = Get-Command python,python3 -CommandType Application -All -ErrorAction SilentlyContinue |
        Where-Object { $_.Source -notmatch '[\\/]WindowsApps[\\/]' } | Select-Object -First 1
    if (!$python) { throw 'Could not unpack the model. Use the offline package or install Python 3.' }
    Write-Host 'Extracting selected keyword files with Python tarfile'
    $unpack = @'
import pathlib, shutil, sys, tarfile
archive = pathlib.Path(sys.argv[1])
with tarfile.open(archive, 'r:bz2') as tar:
    for name in sys.argv[2:]:
        entry = tar.getmember(name)
        if not entry.isfile():
            raise ValueError(name)
        path = archive.parent / name
        path.parent.mkdir(parents=True, exist_ok=True)
        with tar.extractfile(entry) as src, path.open('wb') as out:
            shutil.copyfileobj(src, out)
'@
    & $python.Source -I -c $unpack $Archive @Members
    if ($LASTEXITCODE) { throw 'Unable to unpack the keyword spotter' }
}

try {
    $archive = Get-CheckedModel 'kws-models' "$pack.tar.bz2" '68447f4fbc67e70eee3a93961f36e81e98f47aef73ce7e7ca00885c6cd3616a6'
    $speaker = Get-CheckedModel 'speaker-recongition-models' $voice 'e6af4d4c444f3dab01d991bb9b7d5af98eb979e329f6c8880a19d5553561ed25'
    $files = [ordered]@{
        'encoder.onnx' = 'encoder-epoch-13-avg-2-chunk-8-left-64.int8.onnx'
        'decoder.onnx' = 'decoder-epoch-13-avg-2-chunk-8-left-64.onnx'
        'joiner.onnx' = 'joiner-epoch-13-avg-2-chunk-8-left-64.int8.onnx'
        'tokens.txt' = 'tokens.txt'
    }
    $members = @($files.Values | ForEach-Object { "$pack/$_" })
    Expand-KeywordModel -Archive $archive -Members $members
    Write-Host 'Copying verified model files'
    $source = Join-Path $work $pack
    $kws = Join-Path $Destination 'wake/zh-en-3M'
    $speakerDir = Join-Path $Destination 'speaker'
    [void][IO.Directory]::CreateDirectory($kws)
    [void][IO.Directory]::CreateDirectory($speakerDir)
    foreach ($file in $files.GetEnumerator()) {
        Copy-Item -LiteralPath (Join-Path $source $file.Value) -Destination (Join-Path $kws $file.Key) -Force
    }
    Copy-Item -LiteralPath $speaker -Destination (Join-Path $speakerDir 'campplus.onnx') -Force
    Write-Output "Installed offline keyword and speaker models at $Destination"
} finally {
    Remove-Item -LiteralPath $work -Recurse -Force
}
