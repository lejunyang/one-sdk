  param([string[]] $newPath)
  $separator = [IO.Path]::PathSeparator
  $windowsPath = $separator -eq ';'
  $splitPath = {
    param([string] $value)
    if (!$windowsPath) { return $value.Split($separator) }

    # Skip semicolons inside quotes, preserving the original text of each entry.
    $start = 0
    foreach ($part in [regex]::Matches($value, '"[^"]*(?:"|$)|;')) {
      if ($part.Value -ceq ';') {
        $value.Substring($start, $part.Index - $start)
        $start = $part.Index + 1
      }
    }
    $value.Substring($start)
  }
  if ($windowsPath) {
    $newPath = [string[]]@($newPath -replace '^(.*;.*)$', '"$1"')
  }

  $old = [string[]]@()
  $marker = [Environment]::GetEnvironmentVariable('OSDK_ADDED_PATH_MATCH')
  $moved = [Environment]::GetEnvironmentVariable('OSDK_ZSH_PATH_MOVED')
  if (Test-Path Env:OSDK_ORIGINAL_PATH_SET) {
    $env:PATH = $env:OSDK_ORIGINAL_PATH
    Remove-Item Env:OSDK_ORIGINAL_PATH,Env:OSDK_ORIGINAL_PATH_SET -ErrorAction SilentlyContinue
  } elseif ($env:OSDK_ADDED_PATH) {
    # Git Bash records an MSYS colon-separated list, even in a native child.
    # The displacement record only matters when restoring moved entries.
    if ($windowsPath -and $env:OSDK_ADDED_PATH.StartsWith('/') -and -not $env:OSDK_ADDED_PATH.Contains(';')) {
      $old = $env:OSDK_ADDED_PATH.Split([char]':')
    } else {
      $old = [string[]]@(& $splitPath $env:OSDK_ADDED_PATH)
    }
  }

  $updated = [Collections.Generic.List[string]]::new()
  if ($null -ne $env:PATH) { $updated.AddRange([string[]]@(& $splitPath $env:PATH)) }
  if ($moved) {
    $pathKey = {
      param([string] $entry)
      if ($windowsPath) {
        return ($entry -replace '"' -replace '^/([a-z])(?:/|$)', '$1:\' -replace '/', '\').ToLowerInvariant()
      }
      return $entry
    }
  }
  $insertAt = 0
  foreach ($phase in 'replace', 'record') {
    $needle = $old
    if ($phase -eq 'record') { $needle = $newPath }
    $width = $needle.Count
    $matchesAt = [Collections.Generic.List[int]]::new()
    if ($width) {
      $comparable = $updated
      if ($windowsPath) {
        # Compare native and MSYS drive paths without changing the saved spelling.
        $needle = $needle -replace '"' -replace '^/([a-z])(?:/|$)', '$1:\' -replace '/', '\'
        $comparable = $updated -replace '"' -replace '^/([a-z])(?:/|$)', '$1:\' -replace '/', '\'
      }
      $comparison = if ($windowsPath) { [StringComparison]::OrdinalIgnoreCase } else { [StringComparison]::Ordinal }
      $lastStart = if ($needle.Contains('')) { -1 } else { $updated.Count - $width }
      for ($start = 0; $start -le $lastStart; $start++) {
        $offset = 0
        while ($offset -lt $width -and [string]::Equals($comparable[$start + $offset], $needle[$offset], $comparison)) {
          $offset++
        }
        if ($offset -eq $width) { $matchesAt.Add($start) }
      }
    }

    if ($phase -eq 'replace') {
      for ($index = 0; $index -lt $matchesAt.Count; $index++) {
        if ($null -eq $marker -or $marker -ceq "$($index + 1)/$($matchesAt.Count)") {
          $insertAt = $matchesAt[$index]
          $updated.RemoveRange($insertAt, $width)
          if ($null -ne $marker -and $moved) {
            $fields = $moved.Split([char]':')
            $end = $fields.Length - 1
            if ($end % 4 -eq 0 -and $fields[$end] -ceq '') {
              $oldKeys = $old
              $keys = $updated.ToArray()
              if ($windowsPath) {
                $oldKeys = [string[]]@($old | ForEach-Object { & $pathKey $_ })
                $keys = [string[]]@($keys | ForEach-Object { & $pathKey $_ })
              }
              # Keep a placeholder for the removed segment so each restored
              # entry stays on its original side if it lands at the slot.
              $rebuilt = [Collections.Generic.List[string]]::new()
              $rebuilt.AddRange($updated)
              $rebuilt.Insert($insertAt, '')
              $before = $insertAt
              $positions = [Collections.Generic.List[int]]::new()
              for ($i = 0; $i -lt $end; $i += 4) {
                $flags = $fields[$i]
                if ($flags -ceq 'd') { continue }
                if ($flags -cnotmatch '^[ab]l?r?$') { break }
                $entry = $fields[$i + 3]
                $key = & $pathKey $entry
                # Restore displaced entries and duplicates with a surviving copy.
                if ([Array]::IndexOf($oldKeys, $key) -lt 0 -and [Array]::IndexOf($keys, $key) -lt 0) { continue }
                $at = -1
                if ($flags.Contains('l')) {
                  $left = [Array]::IndexOf($keys, (& $pathKey $fields[$i + 1]))
                  if ($left -ge 0) { $at = $left + 1 }
                }
                if ($at -lt 0 -and $flags.Contains('r')) {
                  $at = [Array]::IndexOf($keys, (& $pathKey $fields[$i + 2]))
                }
                if ($at -lt 0) {
                  $at = if ($flags.Length -eq 1) { $insertAt } else { $updated.Count }
                }
                if ($at -lt $insertAt -or ($at -eq $insertAt -and $flags.StartsWith('b'))) {
                  $before++
                } else {
                  $at++
                }
                $offset = $at
                foreach ($previous in $positions) {
                  if ($previous -le $at) { $offset++ }
                }
                $positions.Add($at)
                if ($windowsPath) {
                  $entry = $entry -replace '^/([a-z])(?:/|$)', '$1:\' -replace '/', '\'
                  if ($entry.Contains(';')) { $entry = '"' + $entry + '"' }
                }
                $rebuilt.Insert($offset, $entry)
              }
              if ($i -eq $end) {
                $rebuilt.RemoveAt($before)
                $updated = $rebuilt
                $insertAt = $before
              }
            }
          }
          break
        }
      }
      $updated.InsertRange($insertAt, $newPath)
    } elseif ($newPath.Count) {
      $env:OSDK_ADDED_PATH_MATCH = "$($matchesAt.IndexOf($insertAt) + 1)/$($matchesAt.Count)"
    }
  }
  Remove-Item Env:OSDK_ZSH_PATH_MOVED,Env:OSDK_ZSH_PATH_PENDING -ErrorAction SilentlyContinue
  if ($null -ne $env:PATH -or $updated.Count) { $env:PATH = $updated -join $separator }
  if ($newPath.Count) {
    $env:OSDK_ADDED_PATH = $newPath -join $separator
  } else {
    Remove-Item Env:OSDK_ADDED_PATH,Env:OSDK_ADDED_PATH_MATCH -ErrorAction SilentlyContinue
  }
