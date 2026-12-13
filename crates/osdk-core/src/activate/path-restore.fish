            # Find anchors in the original survivors. A placeholder separates
            # the two sides of the removed segment during insertion.
            set -l fields (string split : -- "$moved")
            set -l size (count $fields)
            if test (math "($size - 1) % 4") -eq 0; and test "$fields[-1]" = ''
              set -l base $prefix $updated
              set -l rebuilt $prefix '' $updated
              set -l positions
              set -l before_slot $prefix_count
              set -l i 1
              while test $i -lt $size
                set -l flags $fields[$i]
                if test "$flags" = d; set i (math $i + 4); continue; end
                if not string match -qr -- '^[ab]l?r?$' "$flags"; break; end
                set -l left $fields[(math $i + 1)]
                set -l right $fields[(math $i + 2)]
                set -l entry $fields[(math $i + 3)]
                # Fish represents an empty PATH field as '.'.
                if test -z "$left"; set left .; end
                if test -z "$right"; set right .; end
                if test -z "$entry"; set entry .; end
                # Restore displaced entries and duplicates with a surviving copy.
                if not contains -- "$entry" $old; and not contains -- "$entry" $base
                  set i (math $i + 4)
                  continue
                end
                set -l at
                if string match -q '*l*' -- "$flags"
                  set at (contains -i -- "$left" $base)
                end
                if not set -q at[1]; and string match -q '*r*' -- "$flags"
                  set -l next (contains -i -- "$right" $base)
                  if set -q next[1]; set at (math $next - 1); end
                end
                if not set -q at[1]
                  if contains -- "$flags" a b
                    set at $prefix_count
                  else
                    set at (count $base)
                  end
                end
                if test $at -lt $prefix_count; or begin
                    test $at -eq $prefix_count; and string match -q 'b*' -- "$flags"
                  end
                  set before_slot (math $before_slot + 1)
                else
                  set at (math $at + 1)
                end
                set -l offset $at
                for previous in $positions
                  if test $previous -le $at; set offset (math $offset + 1); end
                end
                set -a positions $at
                set -l head
                set -l tail
                if test $offset -gt 0; set head $rebuilt[1..$offset]; end
                set -l next (math $offset + 1)
                if test $next -le (count $rebuilt); set tail $rebuilt[$next..-1]; end
                set rebuilt $head "$entry" $tail
                set i (math $i + 4)
              end
              if test $i -eq $size
                set prefix
                set updated
                if test $before_slot -gt 0; set prefix $rebuilt[1..$before_slot]; end
                set -l next (math $before_slot + 2)
                if test $next -le (count $rebuilt); set updated $rebuilt[$next..-1]; end
              end
            end
