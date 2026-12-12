_osdk_update_path() {
  local _osdk_new="$1" _osdk_old="${OSDK_ADDED_PATH-}" _osdk_marker="${OSDK_ADDED_PATH_MATCH-}"
  local _osdk_has_marker="${OSDK_ADDED_PATH_MATCH+x}" _osdk_path= _osdk_wanted_rank=1
  local _osdk_phase _osdk_needle _osdk_compare _osdk_first _osdk_entry _osdk_left _osdk_right
  local _osdk_matches _osdk_index _osdk_insert=0 _osdk_rank _osdk_width _osdk_count _osdk_end
  local _osdk_moved= _osdk_restore="${OSDK_ZSH_PATH_MOVED-}"
  local -a _osdk_entries _osdk_before _osdk_after
  local IFS=:
@@OSDK_PATH_OPTIONS@@

  if [ -n "${OSDK_ORIGINAL_PATH_SET+x}" ]; then
    export PATH="${OSDK_ORIGINAL_PATH-}"
    unset OSDK_ORIGINAL_PATH OSDK_ORIGINAL_PATH_SET
    _osdk_old=
  fi
  # Terminate each entry with ':', including an empty final entry.
  if [ -n "${PATH+x}" ]; then _osdk_path="$PATH:"; fi
  if [ "$_osdk_has_marker" = x ]; then
@@OSDK_PATH_INHERITED@@
    _osdk_wanted_rank="${_osdk_marker%/*}"
  fi

  for _osdk_phase in replace record; do
    if [ "$_osdk_phase" = replace ]; then
      _osdk_needle=$_osdk_old
    else
      _osdk_needle=$_osdk_new
    fi
    if [ "$_osdk_phase" = record ] && [ -z "$_osdk_needle" ]; then break; fi
    # The dummy final field lets both shells retain all real empty entries.
    _osdk_compare="$_osdk_path."
@@OSDK_PATH_COMPARE@@
    _osdk_matches=0
    _osdk_rank=
    case ":$_osdk_needle:" in
      *::*) _osdk_compare= ;;
    esac
    case ":$_osdk_compare" in
      *":$_osdk_needle:"*)
@@OSDK_PATH_SPLIT@@
        _osdk_count=$((${#_osdk_entries[@]} - 1))
        _osdk_width=${_osdk_needle//[^:]/}
        _osdk_width=$((${#_osdk_width} + 1))
        _osdk_first=${_osdk_needle%%:*}
        _osdk_index=0
        # Split once and compare a window only at matching first entries.
        # Bash 3.2 joins a quoted array slice when IFS is ':'. Iterate the
        # whole array. The width check excludes the final dummy field.
        for _osdk_entry in "${_osdk_entries[@]}"; do
          if [ "$_osdk_entry" = "$_osdk_first" ] &&
             [ "$((_osdk_index + _osdk_width))" -le "$_osdk_count" ] &&
             [ "${_osdk_entries[*]:_osdk_index:_osdk_width}" = "$_osdk_needle" ]; then
            _osdk_matches=$((_osdk_matches + 1))
            if [ "$_osdk_phase" = replace ]; then
              if [ "$_osdk_matches" = "$_osdk_wanted_rank" ]; then
                _osdk_rank=$_osdk_matches
                _osdk_insert=$_osdk_index
              fi
            elif [ "$_osdk_index" = "$_osdk_insert" ]; then
              _osdk_rank=$_osdk_matches
            fi
          fi
          _osdk_index=$((_osdk_index + 1))
        done
        ;;
    esac

    if [ "$_osdk_phase" = replace ]; then
      if [ -n "$_osdk_rank" ] &&
         { [ -z "$_osdk_has_marker" ] || [ "$_osdk_marker" = "$_osdk_rank/$_osdk_matches" ]; }; then
        # Rejoin the original entries on both sides of the match.
        _osdk_compare="$_osdk_path."
@@OSDK_PATH_SPLIT@@
        _osdk_end=$((_osdk_insert + _osdk_width))
        # Bash 3.2 leaks a DEL byte for empty fields in a joined slice.
        # Slice with the default separator, then join each whole array.
        IFS=" "
        _osdk_before=("${_osdk_entries[@]:0:_osdk_insert}")
        _osdk_after=("${_osdk_entries[@]:_osdk_end:_osdk_count-_osdk_end}")
        IFS=:
        _osdk_left=
        _osdk_right=
        if [ "$_osdk_insert" -gt 0 ]; then _osdk_left="${_osdk_before[*]}:"; fi
        if [ "$_osdk_end" -lt "$_osdk_count" ]; then _osdk_right="${_osdk_after[*]}:"; fi
        if [ "$_osdk_has_marker" = x ] && [ -n "$_osdk_restore" ]; then
          _osdk_restore_moved_path
        fi
        _osdk_path=$_osdk_left$_osdk_right
      else
        _osdk_insert=0
        _osdk_left=
        _osdk_right=$_osdk_path
      fi
    else
      export OSDK_ADDED_PATH_MATCH="$_osdk_rank/$_osdk_matches"
    fi

    # Put the new segment at the removed segment's position, or at the front.
    if [ "$_osdk_phase" = replace ] && [ -n "$_osdk_new" ]; then
@@OSDK_PATH_MOVE@@
      _osdk_path="$_osdk_left$_osdk_new:$_osdk_right"
    fi
  done

  if [ -n "${PATH+x}$_osdk_new" ]; then
@@OSDK_PATH_ASSIGN@@
    export PATH
  fi
  if [ -n "$_osdk_new" ]; then
    export OSDK_ADDED_PATH="$_osdk_new"
  else
    unset OSDK_ADDED_PATH OSDK_ADDED_PATH_MATCH
  fi
  if [ -n "$_osdk_moved" ]; then
    export OSDK_ZSH_PATH_MOVED="$_osdk_moved"
  else
    unset OSDK_ZSH_PATH_MOVED
  fi
  unset OSDK_ZSH_PATH_PENDING
}
