param(
    [string]$BinDir = (Join-Path $PSScriptRoot "..\target\debug")
)

$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest
if (Test-Path Variable:PSNativeCommandUseErrorActionPreference) {
    $PSNativeCommandUseErrorActionPreference = $false
}

function Assert-True {
    param(
        [bool]$Condition,
        [string]$Message
    )
    if (-not $Condition) {
        throw $Message
    }
}

function Format-PathHead([string]$Value) {
    ($Value.Split([IO.Path]::PathSeparator) | Select-Object -First 5 | ForEach-Object { "[$_]" }) -join ' '
}

function Assert-ContractOutput {
    param(
        [string]$Shell,
        [int]$ExitCode,
        [string]$StdoutPath,
        [string]$StderrPath
    )
    # Get-Content -Raw returns $null for an empty file. File.ReadAllText keeps
    # that valid diagnostic state as an empty string under StrictMode.
    $stdout = [IO.File]::ReadAllText($StdoutPath).Trim()
    $stderr = [IO.File]::ReadAllText($StderrPath).Trim()
    Assert-True ($ExitCode -eq 23) `
        "$Shell wrapper returned $ExitCode instead of 23 (stdout='$stdout', stderr='$stderr')"
    Assert-True ($stdout -eq "out:first arg") "$Shell stdout mismatch: $stdout"
    Assert-True ($stderr -eq "err:second arg") "$Shell stderr mismatch: $stderr"
}

function Invoke-Stage {
    param(
        [string]$Name,
        [scriptblock]$Action
    )
    $started = Get-Date
    Write-Host "::group::$Name"
    try {
        & $Action
        $elapsed = (Get-Date) - $started
        Write-Host "$Name passed in $([Math]::Round($elapsed.TotalSeconds, 2))s"
    }
    finally {
        Write-Host "::endgroup::"
    }
}

$bin = (Resolve-Path -LiteralPath $BinDir).Path
$sourceOsdk = Join-Path $bin "osdk.exe"
$sourceShim = Join-Path $bin "osdk-shim.exe"
Assert-True (Test-Path -LiteralPath $sourceOsdk -PathType Leaf) "missing $sourceOsdk"
Assert-True (Test-Path -LiteralPath $sourceShim -PathType Leaf) "missing $sourceShim"

$root = Join-Path ([IO.Path]::GetTempPath()) "one sdk 中文 runtime"
$longSegments = 1..8 | ForEach-Object { "segment-$($_)-abcdefghijklmnopqrstuvwxyz" }
$longStateRoot = $root
foreach ($segment in $longSegments) {
    $longStateRoot = Join-Path $longStateRoot $segment
}
Assert-True ($longStateRoot.Length -gt 260) "runtime state path does not exceed legacy MAX_PATH"

try {
    $programDir = Join-Path $root "program files 中文"
    $project = Join-Path $root "project with spaces 中文"
    $install = Join-Path $longStateRoot "installed SDKs"
    $data = Join-Path $root "data"
    $runtime = Join-Path $install "node\1.0.0"
    $stateDirectories = @{
        HOME = Join-Path $longStateRoot "home"
        USERPROFILE = Join-Path $longStateRoot "home"
        OSDK_DATA_DIR = $data
        OSDK_CACHE_DIR = Join-Path $longStateRoot "cache"
        OSDK_CONFIG_DIR = Join-Path $longStateRoot "config"
        OSDK_STORE_DIR = Join-Path $longStateRoot "store"
        OSDK_INSTALL_DIR = $install
        CARGO_HOME = Join-Path $longStateRoot "cargo home"
        RUSTUP_HOME = Join-Path $longStateRoot "rustup home"
        CARGO_TARGET_DIR = Join-Path $longStateRoot "build output"
        TEMP = Join-Path $longStateRoot "temp"
        TMP = Join-Path $longStateRoot "temp"
    }
    foreach ($entry in $stateDirectories.GetEnumerator()) {
        [Environment]::SetEnvironmentVariable($entry.Key, $entry.Value, "Process")
        New-Item -ItemType Directory -Force -Path $entry.Value | Out-Null
    }
    $env:PATH = [Environment]::GetEnvironmentVariable("PATH", "Machine")
    $env:OSDK_OFFLINE = "true"
    Remove-Item Env:GITHUB_TOKEN -ErrorAction SilentlyContinue
    # `osdk run` marks its child with OSDK_TASK so an already-active parent hook
    # cannot overwrite task-specific environment. This script is testing that
    # hook itself, so the nested activation must not inherit the bypass marker.
    Remove-Item Env:OSDK_TASK -ErrorAction SilentlyContinue
    # Drop shell-activation bookkeeping inherited from the caller so the
    # activation/deactivation stage starts clean even when this runs inside an
    # already osdk-activated parent shell.
    Get-ChildItem Env: |
        Where-Object {
            $_.Name -like 'OSDK_ORIG_*' -or
            $_.Name -in @('OSDK_ORIGINAL_PATH', 'OSDK_ORIGINAL_PATH_SET', 'OSDK_ADDED_PATH',
                'OSDK_ADDED_PATH_MATCH', 'OSDK_ZSH_PATH_MOVED', 'OSDK_ZSH_PATH_PENDING',
                'OSDK_MANAGED_ENV')
        } |
        ForEach-Object { Remove-Item ("Env:" + $_.Name) }

    Invoke-Stage "PowerShell Go env/exec first hook and restoration" {
        & (Join-Path $PSScriptRoot 'test-go-proxy-powershell.ps1') -Osdk $sourceOsdk
    }

    Invoke-Stage "prepare isolated fixtures" {
        New-Item -ItemType Directory -Force -Path $programDir, $project, $runtime | Out-Null
        Copy-Item -LiteralPath $sourceOsdk -Destination (Join-Path $programDir "osdk.exe")
        Copy-Item -LiteralPath $sourceShim -Destination (Join-Path $programDir "osdk-shim.exe")
        Set-Content -LiteralPath (Join-Path $project "osdk.toml") -Encoding utf8 -Value @"
[tools]
node = "1.0.0"
"@
        Set-Content -LiteralPath (Join-Path $runtime "node.cmd") -Encoding ascii -Value @"
@echo off
echo out:%~1
echo err:%~2 1>&2
exit /b 23
"@
        Set-Content -LiteralPath (Join-Path $runtime ".osdk-complete") -Encoding ascii -Value ""
    }
    $osdk = Join-Path $programDir "osdk.exe"

    Push-Location $project
    try {
        Invoke-Stage "generate Windows shims" {
            & $osdk reshim | Out-Null
            Assert-True ($LASTEXITCODE -eq 0) "osdk reshim failed"
        }

        $shimCmd = Join-Path $data "shims\node.cmd"
        $shimBash = Join-Path $data "shims\node"
        Assert-True (Test-Path -LiteralPath $shimCmd -PathType Leaf) "missing cmd/PowerShell shim"
        Assert-True (Test-Path -LiteralPath $shimBash -PathType Leaf) "missing Git Bash shim"
        Invoke-Stage "Windows shim contract" {
            # Wrapper serialization is tested byte-for-byte in osdk-core. Here
            # verify the generated artifact still has the cmd entry point and
            # forwards both its own name and every argument to osdk-shim.
            $wrapperText = [Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes($shimCmd))
            Assert-True ($wrapperText.StartsWith("@echo off`r`n")) `
                "generated cmd wrapper is missing its header"
            Assert-True ($wrapperText.Contains("osdk-shim.exe")) `
                "generated cmd wrapper does not reference osdk-shim.exe"
            Assert-True ($wrapperText.EndsWith('" %~n0 %*' + "`r`n")) `
                "generated cmd wrapper does not forward its name and arguments"

            # Execute the copied launcher directly in the same Unicode/space
            # path. This covers resolution, the target .cmd, arguments, streams
            # and exit code without nesting cmd.exe around the generated wrapper;
            # that redundant outer shell deadlocks on GitHub-hosted runners.
            $stdout = Join-Path $root "windows.stdout"
            $stderr = Join-Path $root "windows.stderr"
            & (Join-Path $programDir "osdk-shim.exe") node "first arg" "second arg" `
                1> $stdout 2> $stderr
            $exitCode = $LASTEXITCODE
            Assert-ContractOutput "Windows" $exitCode $stdout $stderr
        }

        $bashCommandInfo = Get-Command bash.exe -ErrorAction SilentlyContinue
        # WSL/Store bash stubs can shadow Git Bash on PATH.
        $bashPath = if ($bashCommandInfo -and
            $bashCommandInfo.Source -notmatch '[\\/](System32|SysWOW64|WindowsApps)[\\/]') {
            $bashCommandInfo.Source
        } else {
            Join-Path $env:ProgramFiles "Git\bin\bash.exe"
        }
        # Git's bin wrapper may prepend directories to the test PATH. Use
        # the MSYS shell itself when both entry points are installed.
        $msysBash = Join-Path (Split-Path -Parent $bashPath) '..\usr\bin\bash.exe'
        if (Test-Path -LiteralPath $msysBash -PathType Leaf) {
            $bashPath = (Resolve-Path -LiteralPath $msysBash).Path
        }
        Assert-True (Test-Path -LiteralPath $bashPath -PathType Leaf) "Git Bash is unavailable"
        Invoke-Stage "Git Bash shim contract" {
            $stdout = Join-Path $root "git-bash.stdout"
            $stderr = Join-Path $root "git-bash.stderr"
            $toBashPath = {
                param([string]$Path)
                $Path.Replace("\", "/")
            }
            $bashCommand = "'$(& $toBashPath $shimBash)' 'first arg' 'second arg' > " +
                "'$(& $toBashPath $stdout)' 2> '$(& $toBashPath $stderr)'"
            & $bashPath --noprofile --norc -c $bashCommand
            $exitCode = $LASTEXITCODE
            Assert-ContractOutput "Git Bash" $exitCode $stdout $stderr
        }

        Invoke-Stage "Git Bash releases the PATH inherited from osdk exec" {
            $outside = Join-Path $root "outside the project"
            New-Item -ItemType Directory -Force -Path $outside | Out-Null
            $left = Join-Path $root "before shims"
            $right = Join-Path $root "after shims"
            $shims = Join-Path $data "shims"
            $childProgram = @'
set -eu
trap 'printf "exec handoff failed at line %s, PATH=%s\n" "$LINENO" "$PATH" >&2' ERR
# The fixture paths are absolute drive paths. Use Bash builtins so this also
# runs with Git installations that omit cygpath.
msys_path() {
    local value=${1//\\//} drive=${1:0:1}
    printf '/%s%s' "${drive,,}" "${value:2}"
}
cli=$(msys_path "$1")
outside=$(msys_path "$2")
shim=$(msys_path "$3")
left=$(msys_path "$4")
right=$(msys_path "$5")
test "$(command -v node)" = "$shim/node"
case "$6" in
    deactivate) eval "$("$cli" deactivate bash)" ;;
    refresh) eval "$("$cli" --offline activate bash)"; cd "$outside"; _osdk_hook ;;
esac
test "$PATH" = "$left:$shim:$right"
test "$(command -v node)" = "$shim/node"
'@
            # Windows command-line quoting changes Bash backslashes in -c
            # programs. Keep the script bytes independent of argv and Git EOL.
            $bashScript = Join-Path $root 'exec-handoff.sh'
            [IO.File]::WriteAllText($bashScript, $childProgram.Replace("`r`n", "`n"))
            $savedPath = $env:PATH
            try {
                $env:PATH = "$left;$shims;$right"
                foreach ($action in 'deactivate', 'refresh') {
                    $childArgs = @('--noprofile', '--norc', $bashScript,
                        $osdk, $outside, $shims, $left, $right, $action)
                    & $osdk --offline exec --no-deps -- $bashPath @childArgs
                    Assert-True ($LASTEXITCODE -eq 0) "Git Bash $action did not restore the inherited PATH"
                }
            }
            finally {
                $env:PATH = $savedPath
            }
        }

        Invoke-Stage "Git Bash activation hands its inserted segment to PowerShell" {
            # The handoff intentionally excludes System32 from PATH. Put the
            # launcher outside the Unicode fixture so it needs no chcp.exe.
            & (Join-Path $PSScriptRoot 'test-git-bash-powershell-handoff.ps1') -Osdk $osdk -Shim $sourceShim -Bash $bashPath -ParentDirectory (Split-Path -Parent $root)
        }

        $originalPath = $env:PATH
        Invoke-Stage "PowerShell activation and deactivation" {
            $originalPrompt = (Get-Item Function:prompt).Definition
            $activation = (& $osdk activate powershell | Out-String)
            Assert-True ($LASTEXITCODE -eq 0) "PowerShell activation rendering failed"
            Invoke-Expression $activation
            # Activation deliberately routes through the generated shims first
            # (see prioritize_managed_paths): the shims directory leads PATH and
            # the selected runtime's bin directory follows it, ahead of the
            # inherited PATH. Assert both instead of the raw install directory.
            $shimsDir = Join-Path $data "shims"
            $parts = $env:PATH -split [IO.Path]::PathSeparator, 3
            Assert-True ($parts.Count -eq 3 -and
                [string]::Equals($parts[0].TrimEnd('\'), $shimsDir, [StringComparison]::OrdinalIgnoreCase) -and
                [string]::Equals($parts[1].TrimEnd('\'), $runtime, [StringComparison]::OrdinalIgnoreCase) -and
                [string]::Equals($parts[2], $originalPath, [StringComparison]::Ordinal)) `
                "Expected PATH to start with [$shimsDir] [$runtime] followed by inherited PATH $(Format-PathHead $originalPath). Actual PATH starts with $(Format-PathHead $env:PATH)"
            # The hook lives on `prompt`, not on PostCommandLookupAction: the
            # latter fired once per command lookup, so a single loop re-ran the
            # whole activation per iteration. Assert the prompt wrapper exists
            # and still returns a prompt string -- a wrapper that forgets to
            # call through would leave the user with a blank prompt.
            Assert-True ((Get-Item Function:prompt).Definition -cne $originalPrompt) `
                "PowerShell activation hook was not installed on the prompt"
            Assert-True (-not [string]::IsNullOrWhiteSpace((prompt))) `
                "PowerShell activation prompt wrapper returned nothing"
            $deactivation = (& $osdk deactivate powershell | Out-String)
            Assert-True ($LASTEXITCODE -eq 0) "PowerShell deactivation rendering failed"
            Invoke-Expression $deactivation
            Assert-True ([string]::Equals($env:PATH, $originalPath, [StringComparison]::Ordinal)) `
                "PowerShell deactivation did not restore PATH. Expected $(Format-PathHead $originalPath). Actual $(Format-PathHead $env:PATH)"
            Assert-True ($null -eq $ExecutionContext.SessionState.InvokeCommand.PostCommandLookupAction) `
                "PowerShell deactivation hook was not removed"
            Assert-True (-not (Test-Path Function:Invoke-OsdkHook)) `
                "PowerShell deactivation function was not removed"
            # Deactivation must hand back a working prompt rather than delete
            # the function it wrapped.
            Assert-True ((Get-Item Function:prompt).Definition -ceq $originalPrompt) `
                "PowerShell deactivation did not restore the original prompt"
            Assert-True (-not [string]::IsNullOrWhiteSpace((prompt))) `
                "PowerShell deactivation left the session without a usable prompt"
        }
    }
    finally {
        Pop-Location
    }

    Write-Host "Windows runtime smoke passed with SDK state under $longStateRoot"
}
finally {
    if ($ExecutionContext.SessionState.InvokeCommand.PostCommandLookupAction) {
        $ExecutionContext.SessionState.InvokeCommand.PostCommandLookupAction = $null
    }
    Remove-Item Function:Invoke-OsdkHook -ErrorAction SilentlyContinue
    Remove-Item -LiteralPath $root -Recurse -Force -ErrorAction SilentlyContinue
}
