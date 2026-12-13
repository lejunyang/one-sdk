# The record contains colon-delimited groups of flags, left anchor, right
# anchor, and entry. 'b' marks entries before the inserted segment. 'l' and
# 'r' distinguish a present anchor from one missing at the edge of PATH.
_osdk_restore_moved_path() {
  local rest=$_osdk_restore flags left right entry prefix at offset previous
  local base=":$_osdk_left$_osdk_right" total=$((_osdk_count - _osdk_width))
  local before_slot=0
  local -a entries positions
  # Bash 3.2 needs a space as IFS for quoted array slices to retain each
  # argument. Use ':' only for the final join below.
  local IFS=" "
  # Keep a placeholder at the slot to distinguish the two sides of it.
  entries=("${_osdk_entries[@]:0:_osdk_insert}" "" "${_osdk_entries[@]:_osdk_end:_osdk_count-_osdk_end}")
  positions=()
  while [ -n "$rest" ]; do
    case $rest in *:*:*:*:*) ;; *) return 0 ;; esac
    flags=${rest%%:*} rest=${rest#*:}
    left=${rest%%:*} rest=${rest#*:}
    right=${rest%%:*} rest=${rest#*:}
    entry=${rest%%:*} rest=${rest#*:}
    case $flags in
      d) continue ;;
      b|a) at=$_osdk_insert ;;
      bl|br|blr|al|ar|alr)
        at=$total
        prefix=${base%%":$left:"*}
        if [[ $flags == *l* ]] && [ "$prefix" != "$base" ]; then
          prefix=${prefix//[^:]/}
          at=$((${#prefix} + 1))
        elif [[ $flags == *r* ]]; then
          prefix=${base%%":$right:"*}
          if [ "$prefix" != "$base" ]; then
            prefix=${prefix//[^:]/}
            at=${#prefix}
          fi
        fi
        ;;
      *) return 0 ;;
    esac
    # An entry the removed segment displaced always returns. A duplicate Zsh
    # collapsed returns only while a copy is still on PATH, so a copy deleted
    # since activation stays deleted.
    case ":$_osdk_old:" in
      *":$entry:"*) ;;
      *) case $base in *":$entry:"*) ;; *) continue ;; esac ;;
    esac
    if (( at < _osdk_insert )) || { (( at == _osdk_insert )) && [[ $flags == b* ]]; }; then
      before_slot=$((before_slot + 1))
    else
      at=$((at + 1))
    fi
    # Use the immutable anchor positions and account for insertions already made.
    offset=$at
    for previous in ${positions[@]+"${positions[@]}"}; do
      if (( previous <= at )); then offset=$((offset + 1)); fi
    done
    positions+=("$at")
    entries=("${entries[@]:0:$offset}" "$entry" "${entries[@]:$offset}")
  done

  _osdk_insert=$((_osdk_insert + before_slot))
  offset=$((_osdk_insert + 1))
  _osdk_before=("${entries[@]:0:_osdk_insert}")
  _osdk_after=("${entries[@]:$offset}")
  IFS=:
  _osdk_left= _osdk_right=
  if (( _osdk_insert > 0 )); then _osdk_left="${_osdk_before[*]}:"; fi
  if (( offset < ${#entries[@]} )); then _osdk_right="${_osdk_after[*]}:"; fi
}
