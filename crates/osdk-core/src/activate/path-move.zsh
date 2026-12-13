_osdk_move_unique_path() {
  local -a base new unique kept_before kept_after record
  local -A seen
  local entry key i left=-1 moved flags n before after
  local source=$_osdk_path.
  new=("${(@s/:/)_osdk_new}")
  base=("${(@s/:/)source}")
  n=$(( ${#base[@]} - 1 ))
  # Fast path for a unique PATH whose entries don't overlap the new segment.
  unique=("${new[@]}" "${base[@]:0:$n}")
  unique=("${(@u)unique[@]}")
  if (( ${#unique[@]} == n + ${#new[@]} )); then return 0; fi

  new=("${(@u)new[@]}")
  _osdk_new="${(j/:/)new[@]}"
  # Prefix keys so an empty directory is also a valid associative index.
  for entry in "${new[@]}"; do
    key=:$entry
    seen[$key]=1
  done
  # The new segment wins even over a matching entry before its slot.
  # Keep the first occurrence of every other entry, as Zsh would.
  for (( i = 0; i <= n; i++ )); do
    if (( i < n )); then
      entry=${base[i]}
      key=:$entry
      if [ -n "${seen[$key]-}" ]; then continue; fi
      seen[$key]=1
      if (( i < _osdk_insert )); then
        kept_before+=("$entry")
      else
        kept_after+=("$entry")
      fi
    fi
    # Record the gap between consecutive survivors, or the edge of PATH.
    for (( moved = left + 1; moved < i; moved++ )); do
      flags=a
      if (( moved < _osdk_insert )); then flags=b; fi
      before= after=
      if (( left >= 0 )); then flags+=l; before=${base[left]}; fi
      if (( i < n )); then flags+=r; after=$entry; fi
      record+=("$flags" "$before" "$after" "${base[moved]}")
    done
    left=$i
  done
  _osdk_insert=${#kept_before[@]} _osdk_left= _osdk_right=
  if (( _osdk_insert )); then _osdk_left="${(j/:/)kept_before[@]}:"; fi
  if (( ${#kept_after[@]} )); then _osdk_right="${(j/:/)kept_after[@]}:"; fi
  # The trailing delimiter preserves empty entries and anchors.
  if (( ${#record[@]} )); then _osdk_moved="${(j/:/)record[@]}:"; fi
}
