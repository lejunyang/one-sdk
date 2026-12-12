param(
    [Parameter(Mandatory)][string]$Osdk,
    [Parameter(Mandatory)][string]$Shim,
    [Parameter(Mandatory)][string]$Bash,
    [string]$ParentDirectory = [IO.Path]::GetTempPath()
)

# Git Bash records the PATH segment it inserted as an MSYS colon-separated
# list. MSYS converts PATH back to drive letters for native children. Exercise
# both its default handling of the record and a verbatim MSYS record.
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
if ($PSVersionTable.PSVersion.Major -lt 7) { throw 'PowerShell 7 required' }
$bashPath = (Resolve-Path -LiteralPath $Bash).Path
$pwsh = (Get-Process -Id $PID).Path
# The parent smoke test points TEMP at its >260-character state directory.
# Keep the scripts and cmd launchers alongside that directory.
$root = Join-Path $ParentDirectory ('osdk-git-bash-handoff-' + [Guid]::NewGuid().ToString('N'))
$original = @{}
$names = @('HOME', 'USERPROFILE', 'OSDK_TASK', 'OSDK_TASK_NAME', 'OSDK_TASK_ROOT', 'OSDK_OFFLINE',
    'OSDK_MANAGED_ENV', 'OSDK_TRUSTED_CONFIG_PATHS', 'OSDK_DATA_DIR', 'OSDK_CONFIG_DIR',
    'OSDK_CACHE_DIR', 'OSDK_STORE_DIR', 'OSDK_INSTALL_DIR', 'OSDK_ORIGINAL_PATH',
    'OSDK_ORIGINAL_PATH_SET', 'OSDK_ADDED_PATH', 'OSDK_ADDED_PATH_MATCH',
    'OSDK_ZSH_PATH_MOVED', 'OSDK_ZSH_PATH_PENDING')
$names += @(Get-ChildItem Env: | Where-Object Name -Like 'OSDK_ORIG_*' | ForEach-Object Name)
foreach ($name in ($names | Select-Object -Unique)) {
    $original[$name] = [Environment]::GetEnvironmentVariable($name, 'Process')
    # PowerShell can coerce $null to an empty string. Bash checks whether
    # OSDK_ORIGINAL_PATH_SET exists, so even an empty marker restores PATH.
    Remove-Item -LiteralPath "Env:$name" -ErrorAction SilentlyContinue
}
try {
    foreach ($kind in @('data', 'config', 'cache', 'store', 'install')) {
        $path = Join-Path $root $kind
        New-Item -ItemType Directory -Path $path -Force | Out-Null
        [Environment]::SetEnvironmentVariable("OSDK_$($kind.ToUpper())_DIR", $path, 'Process')
    }
    $env:HOME = Join-Path $root 'home'
    $env:USERPROFILE = $env:HOME
    New-Item -ItemType Directory -Path $env:HOME -Force | Out-Null
    $env:OSDK_OFFLINE = 'true'
    $env:OSDK_TRUSTED_CONFIG_PATHS = $root
    # reshim links the generated shims to the shim binary beside the CLI.
    $programDir = Join-Path $root 'program'
    New-Item -ItemType Directory -Path $programDir -Force | Out-Null
    $osdkPath = Join-Path $programDir 'osdk.exe'
    Copy-Item -LiteralPath $Osdk -Destination $osdkPath
    Copy-Item -LiteralPath $Shim -Destination (Join-Path $programDir 'osdk-shim.exe')

    $projectA = Join-Path $root 'A'
    $projectB = Join-Path $root 'B'
    $runtime = Join-Path $env:OSDK_INSTALL_DIR 'go/1.22.5'
    $goBin = Join-Path $runtime 'bin'
    foreach ($relative in @('bin', 'pkg/tool', 'src/runtime')) {
        New-Item -ItemType Directory -Path (Join-Path $runtime $relative) -Force | Out-Null
    }
    New-Item -ItemType Directory -Path $projectA, $projectB -Force | Out-Null
    Set-Content -LiteralPath (Join-Path $projectA 'osdk.toml') -Encoding utf8 -Value "[tools]`ngo = `"1.22.5`""
    # Use the CLI's --version output to identify the executable the shim runs.
    Copy-Item -LiteralPath $osdkPath -Destination (Join-Path $goBin 'go.exe')
    Set-Content -LiteralPath (Join-Path $runtime 'src/runtime/runtime.go') -Encoding utf8 -Value 'package runtime'
    Set-Content -LiteralPath (Join-Path $runtime 'VERSION') -Encoding ascii -Value 'go1.22.5'
    Set-Content -LiteralPath (Join-Path $runtime 'go.env') -Encoding ascii -Value 'GOTOOLCHAIN=local'
    Set-Content -LiteralPath (Join-Path $runtime '.osdk-complete') -Encoding ascii -Value ''

    $shims = Join-Path $env:OSDK_DATA_DIR 'shims'
    Push-Location $projectA
    try {
        & $osdkPath --offline reshim
        if ($LASTEXITCODE -ne 0) { throw 'reshim failed' }
    }
    finally { Pop-Location }
    $shimGo = Join-Path $shims 'go.cmd'
    if (-not (Test-Path -LiteralPath $shimGo -PathType Leaf)) { throw "reshim did not generate $shimGo" }

    # The persistent shim sits between two unrelated directories, so the full
    # order and the number of copies can both be checked after each step.
    $left = Join-Path $root 'before shims 中文'
    $middle = Join-Path $root 'removed after handoff'
    $right = Join-Path $root 'after shims'
    New-Item -ItemType Directory -Path $left, $middle, $right -Force | Out-Null

    $child = Join-Path $root 'check.ps1'
    Set-Content -LiteralPath $child -Encoding utf8 -Value @'
param([string]$Osdk, [string]$Mode, [string]$Scenario, [string]$ProjectA, [string]$ProjectB,
    [string]$Shims, [string]$GoBin, [string]$Left, [string]$Middle, [string]$Right)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
function Check([bool]$Condition, [string]$Message) { if (-not $Condition) { throw $Message } }
function MsysPath([string]$Path) { '/' + $Path.Substring(0, 1).ToLowerInvariant() + $Path.Substring(2).Replace('\', '/') }
$original = "$Left;$Shims;$Right"
$active = "$Shims;$GoBin;$Left;$Shims;$Right"
if ($Scenario -eq 'deleted-directory') {
    $active = "$Shims;$GoBin;$Left;$Middle;$Right"
    # The record uses MSYS spelling with lower-case drive letters.
    $restoredShims = $Shims.Substring(0, 1).ToLowerInvariant() + $Shims.Substring(1)
    $restoredRight = $Right.Substring(0, 1).ToLowerInvariant() + $Right.Substring(1)
    $original = "$Left;$restoredShims;$Right;$restoredShims;$restoredRight"
}
# pwsh can put its own directory in front of the inherited PATH. It must
# survive each refresh and deactivation, just like any other user entry.
if ($env:PATH.StartsWith("$PSHOME;", [StringComparison]::OrdinalIgnoreCase)) {
    $prefix = $env:PATH.Substring(0, $PSHOME.Length + 1)
    $active = $prefix + $active
    $original = $prefix + $original
}
Write-Output "inherited PATH=$env:PATH"
Write-Output "inherited OSDK_ADDED_PATH=$env:OSDK_ADDED_PATH"
Write-Output "inherited OSDK_ADDED_PATH_MATCH=$env:OSDK_ADDED_PATH_MATCH"
Check ($env:PATH -ceq $active) "Git Bash did not hand over its inserted segment: $env:PATH"
$msysRecord = "$(MsysPath $Shims):$(MsysPath $GoBin)"
$expectedRecords = @($msysRecord)
if ($Scenario -eq 'inserted-segment') { $expectedRecords += "$Shims;$GoBin" }
Check ($env:OSDK_ADDED_PATH -cin $expectedRecords) "unexpected path record: $env:OSDK_ADDED_PATH"
Check ($env:OSDK_ADDED_PATH_MATCH -ceq '1/1') "unexpected match marker: $env:OSDK_ADDED_PATH_MATCH"
if ($Scenario -eq 'deleted-directory') {
    $moved = $env:OSDK_ZSH_PATH_MOVED
    Check ($moved -and $moved.Contains(":$(MsysPath $Middle):")) 'child did not inherit the middle displacement record'
    Write-Output "inherited OSDK_ZSH_PATH_MOVED=$moved"
    $entries = $env:PATH.Split(';')
    Check (@($entries -ceq $Middle).Count -eq 1) "expected one surviving middle entry: $env:PATH"
    $env:PATH = ($entries -cne $Middle) -join ';'
    Write-Output "edited PATH=$env:PATH"
    $fixtureVersion = (& $Osdk --version | Out-String).Trim()
    Check ($LASTEXITCODE -eq 0 -and $fixtureVersion) 'could not identify the Go fixture'
}
function Assert-Restored([string]$Step) {
    Check ($env:PATH -ceq $original) "$Step left PATH=$env:PATH"
    Check (-not (Test-Path Env:OSDK_ADDED_PATH)) "$Step kept OSDK_ADDED_PATH"
    Check (-not (Test-Path Env:OSDK_ADDED_PATH_MATCH)) "$Step kept OSDK_ADDED_PATH_MATCH"
    Check (-not (Test-Path Env:OSDK_ZSH_PATH_MOVED)) "$Step kept OSDK_ZSH_PATH_MOVED"
    $go = Get-Command go -ErrorAction SilentlyContinue
    Check ($null -ne $go -and $go.Source -eq (Join-Path $Shims 'go.cmd')) "$Step lost the persistent shim: $($go.Source)"
    if ($Scenario -eq 'deleted-directory') {
        # Run the batch file by name on the restored PATH, using the same
        # explicit call as the Windows shim does for a managed .cmd target.
        Write-Output "$Step running go --version via $($go.Source)"
        $process = [Diagnostics.Process]::new()
        try {
            $start = $process.StartInfo
            $start.FileName = [IO.Path]::Combine([Environment]::SystemDirectory, 'cmd.exe')
            $start.Arguments = '/d /s /c call go.cmd --version'
            $start.WorkingDirectory = $ProjectA
            # The parent tests SDK state beyond MAX_PATH. Don't also force
            # cmd.exe to use that directory for its own temporary files.
            $start.Environment['TEMP'] = $ProjectA
            $start.Environment['TMP'] = $ProjectA
            $start.UseShellExecute = $false
            $start.CreateNoWindow = $true
            $start.RedirectStandardInput = $true
            $start.RedirectStandardOutput = $true
            $start.RedirectStandardError = $true
            [void]$process.Start()
            $process.StandardInput.Close()
            $stdout = $process.StandardOutput.ReadToEndAsync()
            $stderr = $process.StandardError.ReadToEndAsync()
            if (-not $process.WaitForExit(30000)) {
                try {
                    $children = Get-Process -Name osdk-shim, go -ErrorAction SilentlyContinue |
                        Where-Object { $_.Path -like "$([IO.Path]::GetDirectoryName($ProjectA))\*" } |
                        ForEach-Object { $_.ProcessName }
                    throw "$Step Go shim timed out after 30 seconds (cmd children: $children)"
                }
                finally { $process.Kill($true) }
            }
            $version = $stdout.GetAwaiter().GetResult().Trim()
            $diagnostic = $stderr.GetAwaiter().GetResult().Trim()
            Check ($process.ExitCode -eq 0) "$Step Go shim exited $($process.ExitCode): $diagnostic"
            Check ($version -ceq $fixtureVersion) "$Step Go shim produced unexpected output: $version"
            Write-Output "$Step shim version=$version"
        }
        finally { $process.Dispose() }
    }
}
if ($Mode -eq 'deactivate') {
    $deactivation = (& $Osdk deactivate powershell | Out-String)
    Check ($LASTEXITCODE -eq 0) 'deactivation rendering failed'
    Invoke-Expression $deactivation
    Assert-Restored 'deactivate'
    Write-Output "deactivated PATH=$env:PATH"
    Invoke-Expression $deactivation
    Assert-Restored 'repeated deactivate'
    Write-Output "deactivated twice PATH=$env:PATH"
}
else {
    # The immediate hook in B must consume the inherited record with the
    # deletion already applied. Subsequent prompts must keep that PATH.
    if ($Scenario -eq 'deleted-directory') { Set-Location -LiteralPath $ProjectB }
    else { Set-Location -LiteralPath $ProjectA }
    $activation = (& $Osdk activate powershell | Out-String)
    Check ($LASTEXITCODE -eq 0) 'activation rendering failed'
    Invoke-Expression $activation
    if ($Scenario -eq 'deleted-directory') {
        Assert-Restored 'first hook in B'
    } else {
        Check ($env:PATH -ceq $active) "activation in A moved PATH: $env:PATH"
        Check ($env:OSDK_ADDED_PATH -ceq "$Shims;$GoBin") "activation in A recorded: $env:OSDK_ADDED_PATH"
        Check ($env:OSDK_ADDED_PATH_MATCH -ceq '1/1') "activation in A marked: $env:OSDK_ADDED_PATH_MATCH"
    }
    Write-Output "activated PATH=$env:PATH"
    Set-Location -LiteralPath $ProjectB
    $null = prompt
    $null = prompt
    Assert-Restored 'refresh in B'
    Write-Output "refreshed PATH=$env:PATH"
}
Write-Output "GIT_BASH_POWERSHELL_HANDOFF_OK scenario=$Scenario mode=$Mode"
'@

    # Git Bash spells drive paths as /c/dir. Use Bash builtins so this also runs
    # with Git installations that omit cygpath.
    $program = @'
set -eu
trap 'printf "PowerShell handoff failed at line %s, PATH=%s\n" "$LINENO" "$PATH" >&2' ERR
msys_path() {
    local value=${1//\\//} drive=${1:0:1}
    printf '/%s%s' "${drive,,}" "${value:2}"
}
cli=$1; pwsh=$2; child=$3; mode=$4
a=$5; b=$6; shims_win=$7; gobin_win=$8; left_win=$9; middle_win=${10}; right_win=${11}; scenario=${12}
shims=$(msys_path "$shims_win"); gobin=$(msys_path "$gobin_win")
left=$(msys_path "$left_win"); middle=$(msys_path "$middle_win"); right=$(msys_path "$right_win")
test -z "${OSDK_ORIGINAL_PATH_SET+x}"
cd "$a"
eval "$("$cli" --offline activate bash)"
if [ "$scenario" = deleted-directory ]; then
    test "$PATH" = "$shims:$gobin:$left:$middle:$right"
    # Exercise the unconverted metadata form. Leave PATH conversion enabled
    # and use default MSYS conversion for the inserted-segment case.
    export MSYS2_ENV_CONV_EXCL="OSDK_ADDED_PATH;OSDK_ZSH_PATH_MOVED"
    # Supply the record a unique Zsh PATH would have produced from
    # left:shims:middle:right:shims:middle:right. Git Bash itself keeps duplicates.
    export OSDK_ZSH_PATH_MOVED="alr:$left:$middle:$shims:al:$right::$shims:al:$right::$middle:al:$right::$right:"
else
    test "$PATH" = "$shims:$gobin:$left:$shims:$right"
fi
test "$OSDK_ADDED_PATH" = "$shims:$gobin"
test "$OSDK_ADDED_PATH_MATCH" = "1/1"
hash -r
test "$(command -v go)" = "$shims/go"
"$pwsh" -NoProfile -NonInteractive -File "$child" -Osdk "$cli" -Mode "$mode" -Scenario "$scenario" -ProjectA "$a" -ProjectB "$b" -Shims "$shims_win" -GoBin "$gobin_win" -Left "$left_win" -Middle "$middle_win" -Right "$right_win"
'@
    $bashScript = Join-Path $root 'handoff.sh'
    [IO.File]::WriteAllText($bashScript, $program.Replace("`r`n", "`n"))
    $savedPath = $env:PATH
    try {
        foreach ($scenario in 'inserted-segment', 'deleted-directory') {
            $env:PATH = if ($scenario -eq 'deleted-directory') {
                "$left;$middle;$right"
            } else {
                "$left;$shims;$right"
            }
            foreach ($mode in 'deactivate', 'refresh') {
                Write-Host "Checking Git Bash -> PowerShell $scenario/$mode"
                $output = @(& $bashPath --noprofile --norc $bashScript $osdkPath $pwsh $child $mode $projectA $projectB $shims $goBin $left $middle $right $scenario 2>&1 |
                    ForEach-Object { Write-Host $_; $_ })
                $code = $LASTEXITCODE
                # The child reports its own result: a PowerShell that starts but
                # runs nothing also exits 0.
                $marker = "GIT_BASH_POWERSHELL_HANDOFF_OK scenario=$scenario mode=$mode"
                if ($code -ne 0 -or $marker -cnotin $output) {
                    throw "Git Bash -> PowerShell $scenario/$mode did not restore PATH (exit $code)"
                }
            }
        }
    }
    finally {
        $env:PATH = $savedPath
    }
}
finally {
    foreach ($name in $original.Keys) {
        if ($null -eq $original[$name]) {
            Remove-Item -LiteralPath "Env:$name" -ErrorAction SilentlyContinue
        } else {
            [Environment]::SetEnvironmentVariable($name, $original[$name], 'Process')
        }
    }
    if (Test-Path -LiteralPath $root) { Remove-Item -LiteralPath $root -Recurse -Force }
}
