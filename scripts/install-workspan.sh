#!/usr/bin/env bash
# Links around the installed `workspan` binary: the stable config-dir anchor, the `ws` alias (and
# the opt-in `wp` one), and the retirement of the `bn` names older installs left behind.

workspan_install_parse() {
  ws_install_preview=0; ws_install_json=0; ws_install_undo_id=""; ws_install_components=""
  mode=full; agents="${BN_INSTALL_AGENT_TOOLS:-0}"; shell_clis="${BN_INSTALL_SHELL_CLIS:-auto}"
  force_home="${BN_FORCE_HOME:-0}"; from_build=0
  local arg explicit=0 install_flags=0
  while [ "$#" -gt 0 ]; do
    arg="$1"; shift
    case "$arg" in
      --preview) ws_install_preview=1 ;;
      --json) ws_install_json=1 ;;
      --components|--undo)
        [ "$#" -gt 0 ] && [ -n "$1" ] || { echo "error: $arg needs a value" >&2; return 1; }
        if [ "$arg" = --components ]; then ws_install_components="$1"; explicit=1
        else ws_install_undo_id="$1"; fi
        shift ;;
      --core) mode=core; install_flags=1 ;;
      --agents) agents=1; install_flags=1 ;;
      --shell-clis) shell_clis=1; install_flags=1 ;;
      --force-home) force_home=1; install_flags=1 ;;
      --from-build) from_build=1; install_flags=1 ;;
      *) echo "error: unknown flag '$arg'" >&2; return 1 ;;
    esac
  done
  [ "$ws_install_json" = 0 ] || [ "$ws_install_preview" = 1 ] || {
    echo "error: --json requires --preview" >&2; return 1;
  }
  if [ -n "$ws_install_undo_id" ]; then
    [ "$explicit:$install_flags" = 0:0 ] || {
      echo "error: --undo cannot be combined with install selection or replacement flags" >&2; return 1;
    }
    return 0
  fi
  if [ "$explicit" = 0 ]; then
    ws_install_components="binaries,links,dependencies,scheduler,mcp,legacy-cleanup"
    if [ "$mode" = full ]; then
      ws_install_components="$ws_install_components,workflow,skills,upstream-skills,graphify,api-anything,instructions,dotfiles,specialists,tmux-config"
    fi
    if [ "$shell_clis" = 1 ] || { [ "$shell_clis" = auto ] && [ "$mode" = full ]; }; then
      ws_install_components="$ws_install_components,shell-clis"
    fi
    [ "$agents" != 1 ] || ws_install_components="$ws_install_components,agent-tools"
  fi
  local component resolved=""
  case "$ws_install_components" in ''|*[!a-z,-]*|,*|*,|*,,*)
    echo "error: expected a comma-separated component list" >&2; return 1 ;;
  esac
  for component in ${ws_install_components//,/ }; do
    case "$component" in
      binaries|links|dependencies|shell-clis|agent-tools|scheduler|mcp|workflow|skills|upstream-skills|graphify|api-anything|instructions|dotfiles|specialists|tmux-config|legacy-cleanup) ;;
      *) echo "error: unknown component '$component'" >&2; return 1 ;;
    esac
  done
  if [ "${BN_INSTALL_DEPS:-1}" = 0 ]; then
    ws_install_components=",${ws_install_components},"
    ws_install_components="${ws_install_components//,dependencies,/,}"
    ws_install_components="${ws_install_components//,shell-clis,/,}"
    ws_install_components="${ws_install_components#,}"; ws_install_components="${ws_install_components%,}"
  fi
  for component in upstream-skills graphify api-anything; do
    case "$component" in
      upstream-skills) arg="${BN_SKIP_UPSTREAM_SKILLS:-0}" ;;
      graphify) arg="${BN_SKIP_GRAPHIFY:-0}" ;;
      api-anything) arg="${BN_SKIP_API_ANYTHING:-0}" ;;
    esac
    if [ "$arg" = 1 ]; then
      ws_install_components=",${ws_install_components},"
      ws_install_components="${ws_install_components//,$component,/,}"
      ws_install_components="${ws_install_components#,}"; ws_install_components="${ws_install_components%,}"
    fi
  done
  for component in binaries legacy-cleanup links dependencies shell-clis agent-tools scheduler mcp \
    workflow skills upstream-skills graphify api-anything instructions dotfiles specialists tmux-config; do
    if workspan_install_selected "$component"; then resolved="$resolved,$component"; fi
  done
  ws_install_components="${resolved#,}"
}

workspan_install_selected() {
  case ",$ws_install_components," in *",$1,"*) return 0 ;; *) return 1 ;; esac
}

workspan_install_layout() {
  bn_home="${BN_HOME:-$HOME/.bn}"
  legacy_cfg="$HOME/.config/bn"
  if [ -n "${BN_HOME:-}" ] || [ -d "$bn_home" ] || [ ! -d "$legacy_cfg" ]; then
    layout=home
    cfgdir="${BN_CONFIG_DIR:-$bn_home/config}"
    if [ -n "${BN_HOME:-}" ] || [ -d "$bn_home/bin" ]; then default_bindir="$bn_home/bin"
    elif [ -d "$HOME/.bin" ]; then default_bindir="$HOME/.bin"
    else default_bindir="$bn_home/bin"; fi
  else
    layout=legacy
    cfgdir="${BN_CONFIG_DIR:-$legacy_cfg}"
    default_bindir="$HOME/.bin"
  fi
  bindir="${BN_BIN_DIR:-$default_bindir}"
  case "$bindir" in /*) ;; *) bindir="$PWD/$bindir" ;; esac
  case "$cfgdir" in /*) ;; *) cfgdir="$PWD/$cfgdir" ;; esac
}

workspan_install_shipped() {
  local gitdir="" common="" candidate head="" location=""
  shipped="$repo"
  if [ -d "$repo/.git" ]; then common="$repo/.git"
  elif [ -f "$repo/.git" ]; then
    IFS= read -r gitdir < "$repo/.git" || return 0
    case "$gitdir" in "gitdir: "*) gitdir="${gitdir#gitdir: }" ;; *) return 0 ;; esac
    case "$gitdir" in /*) ;; *) gitdir="$repo/$gitdir" ;; esac
    if [ -f "$gitdir/commondir" ]; then
      IFS= read -r common < "$gitdir/commondir" || return 0
      case "$common" in /*) ;; *) common="$gitdir/$common" ;; esac
    else common="$gitdir"; fi
  else return 0
  fi
  common=$(cd "$common" 2>/dev/null && pwd -P) || return 0
  # Read metadata directly: even an inspection must not invoke a configured Git fsmonitor.
  for candidate in "$common" "$common"/worktrees/*; do
    [ -f "$candidate/HEAD" ] || continue
    IFS= read -r head < "$candidate/HEAD" || continue
    [ "$head" = "ref: refs/heads/main" ] || continue
    if [ "$candidate" = "$repo/.git" ]; then return 0; fi
    [ -f "$candidate/gitdir" ] || continue
    IFS= read -r location < "$candidate/gitdir" || continue
    location="${location%/.git}"
    if [ -d "$location/config" ]; then shipped="$location"; return 0; fi
  done
}

workspan_install_validate() {
  local component
  for component in links skills specialists scheduler mcp; do
    if workspan_install_selected "$component" && ! workspan_install_selected binaries &&
      [ ! -x "$bindir/workspan" ]; then
      echo "error: $component requires an installed binary or selected binaries component" >&2
      return 1
    fi
  done
  if [ -d "$bindir" ]; then bindir="$(cd "$bindir" && pwd -P)"; fi
  if [ -d "$cfgdir" ]; then cfgdir="$(cd "$cfgdir" && pwd -P)"; fi
  if workspan_install_selected binaries; then
    case "$bindir" in /tmp/*|/var/tmp/*|/private/tmp/*|*/tmp.??????????/*)
      echo "error: refusing to install binaries into a temporary directory" >&2; return 1 ;;
    esac
  fi
  workspan_install_safe_path "$bindir/workspan" &&
    workspan_install_safe_path "$cfgdir/workspan" || {
    echo "error: unsafe installation roots" >&2; return 1;
  }
}

workspan_install_preview_target() {
  local component="$1" target="$2" action="$3" reversibility="$4" state=absent
  if [ -L "$target" ]; then state=existing-link
  elif [ -e "$target" ]; then state=existing-conflict; fi
  if [ "$ws_install_json" = 1 ]; then
    jq -cn --arg component "$component" --arg target "$target" --arg action "$action" \
      --arg reversibility "$reversibility" --arg state "$state" --argjson from_build "$from_build" \
      '{component:$component,target:$target,action:$action,reversibility:$reversibility,state:$state,
        precondition:"revalidate ownership, target and parents before apply",
        network:($reversibility == "retained-external" or ($component == "binaries" and $from_build == 0)),
        privilege:($component == "dependencies" or $component == "shell-clis")}'
  else printf '%s: %s (%s, %s); %s\n' "$component" "$target" "$reversibility" "$state" "$action"
  fi
}

workspan_install_targets() {
  local component="$1" source relative
  case "$component" in
    binaries) printf '%s\0' "$bindir/workspan" "$bindir/workspan-mcp" ;;
    links)
      printf '%s\0' "$cfgdir/workspan" "$bindir/ws" "$bindir/workspan-setup-entire" \
        "$cfgdir/jobs" "$cfgdir/agents" "$cfgdir/crons.toml"
      if [ "${WORKSPAN_INSTALL_WP:-0}" = 1 ]; then printf '%s\0' "$bindir/wp"; fi
      if [ "$layout" = home ] && [ "$cfgdir" != "$legacy_cfg" ]; then printf '%s\0' "$legacy_cfg"; fi
      ;;
    workflow) printf '%s\0' "$cfgdir/repo" ;;
    instructions) printf '%s\0' "$HOME/.copilot/copilot-instructions.md" "$HOME/.claude/CLAUDE.md" ;;
    tmux-config) printf '%s\0' "$HOME/.tmux.conf" ;;
    dotfiles)
      [ -d "$shipped/config/stow" ] || return 0
      while IFS= read -r -d '' source; do
        relative="${source#"$shipped/config/stow/"}"
        printf '%s\0' "$HOME/${relative#*/}"
      done < <(find "$shipped/config/stow" -type f -print0)
      ;;
    *) printf '%s\0' "external:$component" ;;
  esac
}

workspan_install_preview_report() {
  local component report="" reversibility action target status=complete
  if [ "$ws_install_json" = 1 ] && ! command -v jq >/dev/null 2>&1; then
    echo "error: JSON preview needs jq; no changes made (use human --preview)" >&2; return 1
  fi
  if [ -n "$ws_install_undo_id" ]; then
    workspan_install_undo "$ws_install_undo_id"
    return
  fi
  workspan_install_layout
  workspan_install_shipped
  for component in ${ws_install_components//,/ }; do
    reversibility=retained-external
    case "$component" in binaries|links|workflow|instructions|dotfiles|tmux-config) reversibility=receipt-guarded ;; esac
    [ "$reversibility" != retained-external ] || status=external-effects-not-expanded
    action="inspect selection; apply revalidates targets"
    target=component-owned-paths
    case "$component" in
      binaries)
        if [ "$from_build" = 1 ]; then action="copy source-build binaries; validate sources before apply"
        else action="install binaries; release version unknown offline"; fi
        ;;
      dotfiles) target="$HOME"; action="link individual selected stow files; preserve conflicts" ;;
      tmux-config) target="$HOME/.tmux.conf"; action="link config; preserve unowned target without --force-home" ;;
    esac
    case "$component" in
      links) target="$cfgdir"; action="link binary anchor, aliases, setup helper and shipped catalogs; existing binary required" ;;
      workflow) target="$cfgdir/repo"; action="link stable shipped checkout" ;;
      skills|specialists|scheduler|mcp) action="existing or selected binary required; external effects retained" ;;
    esac
    while IFS= read -r -d '' target; do
      report="$report$(workspan_install_preview_target "$component" "$target" "$action" "$reversibility")"$'\n'
    done < <(workspan_install_targets "$component")
  done
  if workspan_install_selected binaries && [ "$from_build" = 0 ]; then status=release-version-unknown
  fi
  if [ "$ws_install_json" = 1 ]; then
    printf '%s' "$report" | jq -s --arg status "$status" '{schema_version:1,status:$status,operations:.}'
  else
    printf '%s' "$report"
    printf 'Preview status: %s; offline, no changes made\n' "$status"
  fi
  [ "$status" = complete ] || return 2
}

# `ws` -> workspan, unless something else already answers to `ws`.
workspan_install_alias() {
  local bindir="$1" alias="$2"
  if [ -L "$bindir/$alias" ] && [ "$(readlink "$bindir/$alias")" = workspan ]; then
    return 0
  fi
  if command -v "$alias" >/dev/null 2>&1 || [ -e "$bindir/$alias" ] || [ -L "$bindir/$alias" ]; then
    echo "note: $alias already exists; leaving it unchanged" >&2
  else
    if [ -n "${ws_install_run:-}" ]; then workspan_install_link workspan "$bindir/$alias"
    else ln -s workspan "$bindir/$alias"; fi || return 1
  fi
}

# Whether $1 is a workspan build that older installs placed under the `bn` name.
workspan_is_legacy_bn() {
  local file="$1"
  [ -f "$file" ] && [ -x "$file" ] || return 1
  "$file" --version 2>/dev/null | grep -qE '^(bn|workspan) [0-9]'
}

# Remove what older installs put under the `bn` names. Only removes what is provably ours: a
# binary (or link to one) that reports itself as bn/workspan. A user's own `bn` stays.
workspan_retire_bn() {
  local bindir="$1" cfgdir="$2" link candidate name
  if [ -L "$cfgdir/bn" ] && { [ ! -e "$cfgdir/bn" ] || workspan_is_legacy_bn "$cfgdir/bn"; }; then
    rm -f "$cfgdir/bn"
    echo "Removed the retired $cfgdir/bn anchor"
  fi
  if workspan_is_legacy_bn "$bindir/bn"; then
    rm -f "$bindir/bn"
    echo "Removed the retired $bindir/bn binary"
  fi
  # bn-mcp only ever came from this installer; drop it once no bn is left beside it.
  if [ ! -e "$bindir/bn" ] && { [ -e "$bindir/bn-mcp" ] || [ -L "$bindir/bn-mcp" ]; }; then
    rm -f "$bindir/bn-mcp"
  fi
  if [ -L "$bindir/bn-setup-entire" ] ||
    { [ -f "$bindir/bn-setup-entire" ] && [ -f "$bindir/workspan-setup-entire" ] &&
      cmp -s "$bindir/bn-setup-entire" "$bindir/workspan-setup-entire"; }; then
    rm -f "$bindir/bn-setup-entire"
  fi
  # Older installs repointed shadowing copies on PATH at $bindir/bn. Drop those links.
  local -a path_dirs
  IFS=':' read -r -a path_dirs <<< "$PATH"
  for candidate in ${path_dirs[@]+"${path_dirs[@]}"} "$HOME/.bin"; do
    [ -d "$candidate" ] || continue
    case "$candidate" in "$HOME"/*) ;; *) continue ;; esac
    for name in bn bn-mcp; do
      [ -L "$candidate/$name" ] || continue
      link="$(readlink "$candidate/$name")"
      [ "$link" = "$bindir/$name" ] || continue
      rm -f "$candidate/$name"
      echo "Removed the retired $candidate/$name link"
    done
  done
}

# Point the stable anchor $cfgdir/workspan at $bindir/workspan, add the aliases, retire `bn`.
workspan_install_links() {
  local bindir="$1" cfgdir="$2" target
  target="$bindir/workspan"
  if [ ! -x "$target" ]; then
    echo "error: $target is missing or not executable; refusing to link $cfgdir/workspan." >&2
    return 1
  fi
  if [ -e "$cfgdir/workspan" ] && [ ! -L "$cfgdir/workspan" ]; then
    echo "error: refusing to replace existing $cfgdir/workspan anchor" >&2
    return 1
  fi
  if [ -n "${ws_install_run:-}" ]; then workspan_install_link "$target" "$cfgdir/workspan"
  else ln -sfn "$target" "$cfgdir/workspan"; fi || return 1
  workspan_install_alias "$bindir" ws || return 1
  if [ "${WORKSPAN_INSTALL_WP:-0}" = 1 ]; then
    workspan_install_alias "$bindir" wp || return 1
  fi
  if [ -z "${ws_install_run:-}" ] ||
    { workspan_install_selected legacy-cleanup && [ "${force_home:-0}" = 1 ]; }; then
    workspan_retire_bn "$bindir" "$cfgdir"
  fi
}
