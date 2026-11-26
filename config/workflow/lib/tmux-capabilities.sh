# POSIX sh helpers. Runtime probes accept an argv prefix, e.g. tmux -S socket
# or ssh host tmux; callers own SSH timeouts and must select an existing server.

wf_tmux_version_of() (
  wf_tmux_version=${1#tmux }
  printf '%s\n' "${wf_tmux_version#next-}"
)

wf_tmux_version_at_least() (
  have=$1
  minimum=$2
  printf '%s\n%s\n' "$have" "$minimum" |
    awk 'BEGIN { ok = 1 } !/^[0-9]+\.[0-9]+[a-z]*$/ { ok = 0 } END { exit !ok }' ||
    return 1
  [ "$(printf '%s\n%s\n' "$minimum" "$have" | sort -V | head -n1)" = "$minimum" ]
)

wf_tmux_server_at_least() (
  minimum=$1
  shift
  [ "$#" -gt 0 ] || set -- tmux
  version=$("$@" display-message -p '#{version}' 2>/dev/null) || return 1
  wf_tmux_version_at_least "$(wf_tmux_version_of "$version")" "$minimum"
)

wf_tmux_has_command() (
  command_name=$1
  shift
  [ "$#" -gt 0 ] || set -- tmux
  commands=$("$@" list-commands 2>/dev/null) || return 1
  printf '%s\n' "$commands" |
    awk -v name="$command_name" '$1 == name { found = 1 } END { exit !found }'
)
