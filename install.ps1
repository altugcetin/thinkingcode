function Install-ThinkingCode {
    $ErrorActionPreference = 'Stop'
    $ProgressPreference = 'SilentlyContinue'
    $repo = 'altugcetin/thinkingcode'
    $asset = 'thinkingcode-windows-x86_64.exe'
    $url = "https://github.com/$repo/releases/latest/download/$asset"
    $dir = if ($env:THINKINGCODE_BIN) { $env:THINKINGCODE_BIN } else { Join-Path $env:LOCALAPPDATA 'Programs\ThinkingCode' }
    $exe = Join-Path $dir 'thinkingcode.exe'
    $old = Join-Path $dir 'thinkingcode.old.exe'
    $new = Join-Path $dir 'thinkingcode.new.exe'
    New-Item -ItemType Directory -Force -Path $dir | Out-Null
    try {
        Invoke-WebRequest -UseBasicParsing $url -OutFile $new
    } catch {
        if (-not (Get-Command gh -ErrorAction SilentlyContinue)) { throw "Could not download $url" }
        gh release download --repo $repo --pattern $asset --output $new --clobber
        if ($LASTEXITCODE -ne 0) { throw "Could not download $url" }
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
