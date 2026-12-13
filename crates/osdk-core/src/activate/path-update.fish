  set -l old $OSDK_ADDED_PATH
  if set -q OSDK_ORIGINAL_PATH_SET
    set -gx PATH $OSDK_ORIGINAL_PATH
    set -e OSDK_ORIGINAL_PATH OSDK_ORIGINAL_PATH_SET; or true
    set old
  end

  set -l updated $PATH
  set -l prefix
  set -l marker $OSDK_ADDED_PATH_MATCH
  set -l moved $OSDK_ZSH_PATH_MOVED
@@OSDK_PATH_INHERITED@@
  for phase in replace record
    set -l needle $old
    if test "$phase" = record
      set -q __osdk_new[1]; or break
      set needle $__osdk_new
    end
    set -l matches
    set -l width (count $needle)
    set -l comparable
    set -l before
    if test $width -gt 0; and not contains -- '' $needle
      # Delimit both ends. The trailing colon also keeps embedded newlines
      # when string collect removes the output terminator.
      set comparable (string join : -- '' $updated '' | string collect)
      set before (string join : -- '' $prefix '' | string collect)
      set -l segment (string join : -- $needle '' | string collect)
@@OSDK_PATH_COMPARE@@
      set -l literal (string escape --style=regex -- "$segment" | string collect)
      # Match just the separator before each full segment so overlaps count.
      set matches (string match --regex --all --index -- ":(?=$literal)" "$comparable")
    end

    set -l total (count $matches)
    if test "$phase" = replace
      set -l rank 1
      for match in $matches
        if not set -q marker[1]; or test "$marker" = "$rank/$total"
          set -l position (string split -m 1 ' ' -- "$match")[1]
          set -l left (string sub -l (math $position - 1) -- "$comparable" | string collect)
          set -l prefix_count (count (string match -ra -- : "$left"))
          if test $prefix_count -gt 0
            set prefix $updated[1..$prefix_count]
          end
          set -l end (math $prefix_count + $width)
          set -e updated[1..$end]
          if set -q marker[1] moved[1]
@@OSDK_PATH_RESTORE@@
          end
          break
        end
        set rank (math $rank + 1)
      end
      set updated $prefix $__osdk_new $updated
    else
      set -l position (string length -- "$before")
      set -l rank (contains -i -- "$position 1" $matches)
      set -gx OSDK_ADDED_PATH_MATCH "$rank/$total"
    end
  end
  set -e OSDK_ZSH_PATH_MOVED OSDK_ZSH_PATH_PENDING; or true
  set -gx PATH $updated
  if set -q __osdk_new[1]
    set -gx OSDK_ADDED_PATH $__osdk_new
  else
    set -e OSDK_ADDED_PATH OSDK_ADDED_PATH_MATCH; or true
  end
end
