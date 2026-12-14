$ErrorActionPreference = 'Stop'

function Install-ThinkingCode {
    $repo = 'altugcetin/thinkingcode'
    $asset = 'thinkingcode-windows-x86_64.exe'
    $dir = if ($env:THINKINGCODE_BIN) { $env:THINKINGCODE_BIN } else { Join-Path $env:LOCALAPPDATA 'Programs\ThinkingCode' }
    $exe = Join-Path $dir 'thinkingcode.exe'
    $old = Join-Path $dir 'thinkingcode.old.exe'
    $new = Join-Path $dir 'thinkingcode.new.exe'
    New-Item -ItemType Directory -Force -Path $dir | Out-Null
    if (Get-Command gh -ErrorAction SilentlyContinue) {
        gh release download --repo $repo --pattern $asset --output $new --clobber
        if ($LASTEXITCODE -ne 0) { throw 'The download failed. Run: gh auth login' }
    } else {
        Invoke-WebRequest -UseBasicParsing "https://github.com/$repo/releases/latest/download/$asset" -OutFile $new
    }
    $version = & $new --version
    if ($LASTEXITCODE -ne 0) { throw 'The downloaded file does not run here.' }
    if (Test-Path $exe) {
        Remove-Item $old -Force -ErrorAction SilentlyContinue
        Move-Item $exe $old -Force
    }
    Move-Item $new $exe -Force
    $path = [Environment]::GetEnvironmentVariable('Path', 'User')
    if (($path -split ';') -notcontains $dir) {
        [Environment]::SetEnvironmentVariable('Path', "$dir;$path", 'User')
    }
    if (($env:Path -split ';') -notcontains $dir) {
        $env:Path = "$dir;$env:Path"
    }
    Write-Host "Installed $version to $exe"
}

Install-ThinkingCode
