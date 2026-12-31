# Install or upgrade Bonsai on Windows from a signed GitHub release.
#
#   irm https://raw.githubusercontent.com/strozynskiw/bonsai/master/install.ps1 | iex
#
# Bonsai runs its commands in the Bash that comes with Git for Windows. This
# finds that Bash and starts install.sh in it, so that every system installs
# through the same signature and checksum checks. install.sh lists the settings.
# BONSAI_INSTALL_SCRIPT names a local copy of install.sh to run instead.

& {
    $ErrorActionPreference = 'Stop'
    # Older systems offer less by default, which GitHub refuses.
    [Net.ServicePointManager]::SecurityProtocol =
        [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

    $folders = @()
    foreach ($key in 'HKLM:\SOFTWARE\GitForWindows', 'HKCU:\SOFTWARE\GitForWindows') {
        $folders += (Get-ItemProperty -Path $key -ErrorAction SilentlyContinue).InstallPath
    }
    $git = Get-Command git.exe -CommandType Application -ErrorAction SilentlyContinue |
        Select-Object -First 1
    if ($git) { $folders += Split-Path (Split-Path $git.Source) }
    $folders += "$env:ProgramFiles\Git", "$env:LOCALAPPDATA\Programs\Git"
    $bash = $folders | Where-Object { $_ } | ForEach-Object { "$_\bin\bash.exe" } |
        Where-Object { Test-Path -LiteralPath $_ -PathType Leaf } | Select-Object -First 1
    if (-not $bash) {
        throw 'Bonsai needs Git for Windows. Install it with "winget install --id Git.Git -e", then run this again.'
    }

    $download = $null
    try {
        $script = $env:BONSAI_INSTALL_SCRIPT
        if (-not $script) {
            $download = Join-Path ([IO.Path]::GetTempPath()) "bonsai-install-$([guid]::NewGuid()).sh"
            $script = $download
            Invoke-WebRequest -UseBasicParsing -OutFile $script `
                -Uri 'https://raw.githubusercontent.com/strozynskiw/bonsai/master/install.sh'
        }
        & $bash ($script -replace '\\', '/')
        if ($LASTEXITCODE -ne 0) { throw "Bonsai was not installed (exit code $LASTEXITCODE)." }
    }
    finally {
        if ($download) { Remove-Item -LiteralPath $download -Force -ErrorAction SilentlyContinue }
    }
}
