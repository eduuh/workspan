#!/usr/bin/env bash

workspan_install_hash() {
  if command -v sha256sum >/dev/null 2>&1; then sha256sum | cut -d ' ' -f1
  elif command -v shasum >/dev/null 2>&1; then shasum -a 256 | cut -d ' ' -f1
  else echo "error: SHA-256 support is required before installation" >&2; return 1
  fi
}

workspan_install_fingerprint() {
  local path="$1" mode digest
  if [ -L "$path" ]; then
    printf 'link:%s' "$(readlink "$path")"
  elif [ -f "$path" ]; then
    mode=$(stat -c %a "$path" 2>/dev/null || stat -f %Lp "$path") || return 1
    digest=$(workspan_install_hash < "$path") || return 1
    printf 'file:%s:%s' "$mode" "$digest"
  elif [ -e "$path" ]; then
    echo "error: unsupported target type: $path" >&2; return 1
  else printf absent
  fi
}

workspan_install_rename() {
  case "$(uname -s)" in
    Darwin) mv -fh "$1" "$2" ;;
    *) mv -fT "$1" "$2" ;;
  esac
}

workspan_install_state() {
  local path="$1" state="$2"
  [ ! -L "$path.next" ] || return 1
  printf '%s' "$state" > "$path.next" && workspan_install_rename "$path.next" "$path"
}

workspan_install_safe_path() {
  local path="$1" parent
  case "$path" in /*) ;; *) return 1 ;; esac
  case "$path" in *$'\n'*|*$'\t'*|*/../*|*/./*|*/..|*/.) return 1 ;; esac
  parent=$(dirname "$path")
  while [ "$parent" != / ]; do
    [ ! -L "$parent" ] || return 1
    parent=$(dirname "$parent")
  done
}

workspan_install_target_allowed() {
  local target="$1"
  workspan_install_safe_path "$target" || return 1
  case "$target" in "$ws_install_store"|"$ws_install_store"/*) return 1 ;; esac
  case "$target" in "$HOME"/*) return 0 ;; esac
  if [ -n "${BN_HOME:-}" ] && [ "$BN_HOME" != / ]; then
    case "$target" in "$BN_HOME"/*) return 0 ;; esac
  fi
  if [ -n "${BN_BIN_DIR:-}" ] && [ "$BN_BIN_DIR" != / ]; then
    case "$target" in "$BN_BIN_DIR"/*) return 0 ;; esac
  fi
  if [ -n "${BN_CONFIG_DIR:-}" ] && [ "$BN_CONFIG_DIR" != / ]; then
    case "$target" in "$BN_CONFIG_DIR"/*) return 0 ;; esac
  fi
  return 1
}

# A directory owned by this user that nobody else can read, write or enter. Special bits grant no
# access: a setgid parent passes its bit down, so a private directory there is 2700, not 700.
workspan_install_private_dir() {
  local path="$1" mode
  [ -d "$path" ] && [ -O "$path" ] || return 1
  mode=$(stat -c %a "$path" 2>/dev/null || stat -f %Lp "$path") || return 1
  case "$mode" in 700|[0-7]700) return 0 ;; *) return 1 ;; esac
}

workspan_install_store() {
  ws_install_store="${XDG_STATE_HOME:-$HOME/.local/state}/workspan/installations"
  workspan_install_safe_path "$ws_install_store/receipt" || {
    echo "error: unsafe installation receipt store" >&2; return 1;
  }
  if [ -e "$ws_install_store" ]; then
    workspan_install_private_dir "$ws_install_store" || {
      echo "error: receipt store must be private and owned by this user" >&2; return 1;
    }
  fi
  [ ! -L "$ws_install_store/owners" ] || return 1
}

workspan_install_lock() {
  local pid
  mkdir -p "$ws_install_store"
  chmod 700 "$ws_install_store"
  if [ -e "$ws_install_store/recovery" ]; then
    echo "error: interrupted lock recovery; inspect the receipt store before retrying" >&2
    return 1
  fi
  if ! mkdir "$ws_install_store/lock" 2>/dev/null; then
    [ ! -L "$ws_install_store/lock" ] || return 1
    mkdir "$ws_install_store/recovery" 2>/dev/null || return 1
    pid=$(cat "$ws_install_store/lock/pid" 2>/dev/null || true)
    case "$pid" in ''|*[!0-9]*)
      rmdir "$ws_install_store/recovery"
      echo "error: unrecognized installer lock; inspect before retrying" >&2; return 1 ;;
    esac
    if kill -0 "$pid" 2>/dev/null; then
      rmdir "$ws_install_store/recovery"
      echo "error: another installation or undo is active" >&2; return 1
    fi
    if ! { rm "$ws_install_store/lock/pid" && rmdir "$ws_install_store/lock" &&
      mkdir "$ws_install_store/lock"; }; then
      rmdir "$ws_install_store/recovery"
      return 1
    fi
    printf '%s\n' "$$" > "$ws_install_store/lock/pid"
    rmdir "$ws_install_store/recovery"
    return 0
  fi
  printf '%s\n' "$$" > "$ws_install_store/lock/pid"
}

workspan_install_exit() {
  local status="$?"
  if [ -n "${ws_install_run:-}" ] && [ "$(cat "$ws_install_run/status")" = in-progress ]; then
    workspan_install_state "$ws_install_run/status" partial
  fi
  rm -f "$ws_install_store/lock/pid"
  rmdir "$ws_install_store/lock"
  return "$status"
}

workspan_install_begin() {
  workspan_install_store || return 1
  umask 077
  workspan_install_lock || return 1
  trap workspan_install_exit EXIT
  trap 'exit 130' INT
  trap 'exit 143' TERM
  ws_install_run=$(mktemp -d "$ws_install_store/run.XXXXXXXXXX")
  ws_install_id=$(basename "$ws_install_run")
  ws_install_count=0
  printf '1\n' > "$ws_install_run/version"
  printf in-progress > "$ws_install_run/status"
  printf '%s\n' "$ws_install_components" > "$ws_install_run/components"
  printf '%s\n' "${repo:-unknown}" > "$ws_install_run/installer-source"
  if [ -f "${repo:-}/install.sh" ]; then
    workspan_install_hash < "$repo/install.sh" > "$ws_install_run/installer-hash"
  fi
  printf '%s\n' "${from_build:-0}" > "$ws_install_run/from-build"
  printf '%s\n' "${bindir:-${BN_BIN_DIR:-}}" > "$ws_install_run/bin-root"
  printf '%s\n' "${cfgdir:-${BN_CONFIG_DIR:-}}" > "$ws_install_run/config-root"
  printf '%s\n' "${bn_home:-${BN_HOME:-}}" > "$ws_install_run/home-root"
  mkdir "$ws_install_run/operations"
  mkdir -p "$ws_install_store/owners"
  echo "Installation receipt: $ws_install_id"
}

workspan_install_owner() {
  printf '%s' "$1" | workspan_install_hash
}

workspan_install_publish() {
  local kind="$1" source="$2" target="$3" component="${4:-binaries}"
  local before after key owner operation parent entry claim previous
  case "$kind" in link|binary|file) ;; *) return 1 ;; esac
  workspan_install_target_allowed "$target" || {
    echo "error: unsafe install target: $target" >&2; return 1;
  }
  case "$source" in *$'\n'*|*$'\t'*) echo "error: unsupported source path" >&2; return 1 ;; esac
  before=$(workspan_install_fingerprint "$target") || return 1
  if [ "$kind" = link ]; then after="link:$source"
  else
    [ -f "$source" ] || return 1
    if [ "$kind" = binary ]; then after="file:755:$(workspan_install_hash < "$source")" || return 1
    else after="file:600:$(workspan_install_hash < "$source")" || return 1; fi
  fi
  key=$(workspan_install_owner "$target") || return 1
  owner="$ws_install_store/owners/$key"
  previous=""
  if [ -f "$owner" ] && [ ! -L "$owner" ]; then
    previous=$(cat "$owner")
    case "$previous" in run.*/*) ;; *) return 1 ;; esac
    case "$previous" in *[!a-zA-Z0-9./]*|*..*) return 1 ;; esac
    previous="${previous%/*}/operations/${previous##*/}"
    [ ! -L "$ws_install_store/${previous%%/*}" ] &&
      [ ! -L "$ws_install_store/$previous" ] &&
      [ -f "$ws_install_store/$previous/status" ] &&
      [ "$(cat "$ws_install_store/$previous/status")" = applied ] || {
      echo "error: resolve incomplete receipt before replacing $target" >&2; return 1;
    }
    [ "$(cat "$ws_install_store/$previous/after")" = "$before" ] || previous=""
  fi
  if [ "$before" != absent ] && [ "${force_home:-0}" != 1 ] && [ -z "$previous" ]; then
    if [ "$before" = "$after" ]; then return 0; fi
    echo "note: preserving unowned or edited $target (use --force-home to replace)" >&2
    ws_install_conflicts=1; return 0
  fi
  ws_install_count=$((ws_install_count + 1))
  printf -v entry '%08d' "$ws_install_count"
  operation="$ws_install_run/operations/$entry"
  mkdir "$operation" &&
    printf '%s' "$target" > "$operation/target" &&
    printf '%s' "$component" > "$operation/component" &&
    printf '%s' "$before" > "$operation/before" &&
    printf '%s' "$after" > "$operation/after" || return 1
  parent=$(dirname "$target")
  mkdir -p "$parent" || return 1
  printf '%s' "$(cd "$parent" && pwd -P)" > "$operation/parent" || return 1
  if [ -f "$owner" ] && [ ! -L "$owner" ]; then cp "$owner" "$operation/previous-owner" || return 1; fi
  if [ -L "$target" ]; then readlink "$target" > "$operation/link" || return 1
  elif [ -f "$target" ] && [ "$before" != "$after" ]; then
    cp "$target" "$operation/backup" &&
      chmod 600 "$operation/backup" &&
      printf '%s' "$(stat -c %a "$target" 2>/dev/null || stat -f %Lp "$target")" > "$operation/mode" &&
      workspan_install_hash < "$operation/backup" > "$operation/backup-hash" || return 1
    [ "$(workspan_install_fingerprint "$target")" = "$before" ] || return 1
  fi
  workspan_install_state "$operation/status" prepared || return 1
  claim="$ws_install_id/$entry"
  [ ! -L "$owner" ] && [ ! -L "$owner.next" ] || return 1
  printf '%s' "$claim" > "$owner.next" && mv "$owner.next" "$owner" || return 1
  [ "$(workspan_install_fingerprint "$target")" = "$before" ] || return 1
  case "$kind" in
    link)
      entry=$(mktemp "$parent/.workspan-link.XXXXXXXXXX") || return 1
      printf '%s' "$entry" > "$operation/staging" || return 1
      rm "$entry" && ln -s "$source" "$entry" && workspan_install_rename "$entry" "$target" || return 1
      ;;
    binary)
      ws_install_operation="$operation"
      atomic_install "$source" "$target" || return 1
      unset ws_install_operation
      ;;
    file)
      entry=$(mktemp "$parent/.workspan-file.XXXXXXXXXX") || return 1
      printf '%s' "$entry" > "$operation/staging" || return 1
      cp "$source" "$entry" && chmod 600 "$entry" && workspan_install_rename "$entry" "$target" || return 1
      ;;
  esac
  [ "$(workspan_install_fingerprint "$target")" = "$after" ] || return 1
  workspan_install_state "$operation/status" applied
}

workspan_install_link() {
  workspan_install_publish link "$1" "$2" "${3:-links}"
}

workspan_install_external() {
  printf '%s\n' "$1" >> "$ws_install_run/retained"
}

workspan_install_finish() {
  local status=0
  if [ "${ws_install_conflicts:-0}" = 1 ]; then
    workspan_install_state "$ws_install_run/status" partial || return 1
    echo "Installation partial: conflicts; receipt $ws_install_id" >&2
    status=2
  else
    workspan_install_state "$ws_install_run/status" complete || return 1
  fi
  if [ -f "$ws_install_run/retained" ]; then
    echo "Retained external effects (not covered by undo):" >&2
    cat "$ws_install_run/retained" >&2 || return 1
  fi
  return "$status"
}

workspan_install_cleanup_staging() {
  local operation="$1" target="$2" stage fingerprint
  [ -e "$operation/staging" ] || return 0
  [ -f "$operation/staging" ] && [ ! -L "$operation/staging" ] || return 1
  stage=$(cat "$operation/staging")
  case "$stage" in
    "$(dirname "$target")"/.workspan-link.*|"$(dirname "$target")"/.workspan-file.*|\
    "$(dirname "$target")"/.workspan-undo.*|"$(dirname "$target")/.$(basename "$target")."*) ;;
    *) return 1 ;;
  esac
  workspan_install_safe_path "$stage" || return 1
  [ -e "$stage" ] || [ -L "$stage" ] || return 0
  fingerprint=$(workspan_install_fingerprint "$stage") || return 1
  [ "$fingerprint" = "$(cat "$operation/after")" ] ||
    [ "$fingerprint" = "$(cat "$operation/before")" ] || return 1
  rm -f "$stage"
}

workspan_install_undo_operation() {
  local operation="$1" target before after current key owner state tmp mode
  [ -d "$operation" ] && [ ! -L "$operation" ] || return 1
  for state in target before after parent status; do
    [ -f "$operation/$state" ] && [ ! -L "$operation/$state" ] || return 1
  done
  state=$(cat "$operation/status")
  case "$state" in undone) return 0 ;; prepared|applied) ;; *) return 1 ;; esac
  target=$(cat "$operation/target")
  workspan_install_target_allowed "$target" || return 1
  [ -d "$(dirname "$target")" ] || return 1
  [ "$(cd "$(dirname "$target")" && pwd -P)" = "$(cat "$operation/parent")" ] || return 1
  before=$(cat "$operation/before"); after=$(cat "$operation/after")
  current=$(workspan_install_fingerprint "$target") || return 1
  key=$(workspan_install_owner "$target")
  owner="$ws_install_store/owners/$key"
  # Ownership may be not yet claimed, or already restored before its journal acknowledgment.
  if ! { [ -f "$owner" ] && [ ! -L "$owner" ] &&
    [ "$(cat "$owner")" = "$ws_install_id/$(basename "$operation")" ]; }; then
    [ "$current" = "$before" ] || return 1
    if [ -e "$operation/previous-owner" ] || [ -L "$operation/previous-owner" ]; then
      [ -f "$operation/previous-owner" ] && [ ! -L "$operation/previous-owner" ] &&
        [ -f "$owner" ] && [ ! -L "$owner" ] &&
        cmp -s "$operation/previous-owner" "$owner" || return 1
    else
      [ ! -e "$owner" ] && [ ! -L "$owner" ] || return 1
    fi
    workspan_install_state "$operation/status" undone
    return
  fi
  workspan_install_cleanup_staging "$operation" "$target" || return 1
  if [ "$current" != "$before" ]; then
    [ "$current" = "$after" ] || return 1
    case "$before" in
      absent) rm -f "$target" ;;
      link:*)
        [ -f "$operation/link" ] && [ ! -L "$operation/link" ] || return 1
        [ "link:$(cat "$operation/link")" = "$before" ] || return 1
        tmp=$(mktemp "$(dirname "$target")/.workspan-undo.XXXXXXXXXX")
        printf '%s' "$tmp" > "$operation/staging" || return 1
        rm "$tmp"
        ln -s "$(cat "$operation/link")" "$tmp" && workspan_install_rename "$tmp" "$target" || return 1
        ;;
      file:*)
        for state in backup backup-hash mode; do
          [ -f "$operation/$state" ] && [ ! -L "$operation/$state" ] || return 1
        done
        [ "$(workspan_install_hash < "$operation/backup")" = "$(cat "$operation/backup-hash")" ] || return 1
        mode=$(cat "$operation/mode")
        case "$mode" in ''|*[!0-7]*) return 1 ;; esac
        [ "file:$mode:$(cat "$operation/backup-hash")" = "$before" ] || return 1
        tmp=$(mktemp "$(dirname "$target")/.workspan-undo.XXXXXXXXXX")
        printf '%s' "$tmp" > "$operation/staging" || return 1
        cp "$operation/backup" "$tmp" && chmod "$mode" "$tmp" && workspan_install_rename "$tmp" "$target" || return 1
        ;;
      *) return 1 ;;
    esac
  fi
  if [ -f "$operation/previous-owner" ] && [ ! -L "$operation/previous-owner" ]; then
    cp "$operation/previous-owner" "$owner"
  else rm -f "$owner"
  fi
  workspan_install_state "$operation/status" undone
}

workspan_install_undo_preview() {
  local operation target eligible current owner report="" failed=0 field state
  for operation in "$ws_install_run"/operations/*; do
    [ -e "$operation" ] || continue
    eligible=true; target="[invalid operation]"
    [ -d "$operation" ] && [ ! -L "$operation" ] || eligible=false
    for field in target after parent status; do
      [ -f "$operation/$field" ] && [ ! -L "$operation/$field" ] || eligible=false
    done
    if [ "$eligible" = true ]; then
      target=$(cat "$operation/target"); state=$(cat "$operation/status")
      if [ "$state" != undone ]; then
        workspan_install_target_allowed "$target" || eligible=false
        if [ "$eligible" = true ]; then
          owner="$ws_install_store/owners/$(workspan_install_owner "$target")"
          current=$(workspan_install_fingerprint "$target") || eligible=false
          [ "$current" = "$(cat "$operation/after")" ] || eligible=false
          [ -f "$owner" ] && [ ! -L "$owner" ] &&
            [ "$(cat "$owner")" = "$ws_install_id/$(basename "$operation")" ] || eligible=false
        fi
      fi
    fi
    [ "$eligible" = true ] || failed=1
    if [ "${ws_install_json:-0}" = 1 ]; then
      report="$report$(jq -cn --arg target "$target" --argjson eligible "$eligible" \
        '{target:$target,eligible:$eligible,action:"restore verified preimage only"}')"$'\n'
    else printf 'undo %s: eligible=%s (apply revalidates backups and parents)\n' "$target" "$eligible"
    fi
  done
  if [ -e "$ws_install_run/retained" ]; then failed=1; fi
  if [ "${ws_install_json:-0}" = 1 ]; then
    printf '%s' "$report" | jq -s --arg receipt "$ws_install_id" --argjson partial "$failed" \
      '{schema_version:1,receipt:$receipt,partial:($partial == 1),operations:.}'
  else printf 'Undo preview: %s; no changes made; partial=%s\n' "$ws_install_id" "$failed"
  fi
  [ "$failed" = 0 ] || return 2
}

workspan_install_undo() {
  local id="$1" operation failed=0
  case "$id" in run.*) ;; *) echo "error: invalid receipt ID" >&2; return 1 ;; esac
  case "$id" in *[!a-zA-Z0-9.]*) echo "error: invalid receipt ID" >&2; return 1 ;; esac
  workspan_install_store || return 1
  ws_install_run="$ws_install_store/$id"; ws_install_id="$id"
  [ ! -L "$ws_install_run" ] && workspan_install_private_dir "$ws_install_run" &&
    [ -f "$ws_install_run/status" ] && [ ! -L "$ws_install_run/status" ] &&
    [ -f "$ws_install_run/version" ] && [ ! -L "$ws_install_run/version" ] &&
    [ "$(cat "$ws_install_run/version")" = 1 ] &&
    [ -d "$ws_install_run/operations" ] && [ ! -L "$ws_install_run/operations" ] || {
    echo "error: unsupported or invalid installation receipt" >&2; return 1;
  }
  if [ "${ws_install_preview:-0}" = 1 ]; then
    workspan_install_undo_preview
    return
  fi
  umask 077
  workspan_install_lock || return 1
  trap workspan_install_exit EXIT
  trap 'exit 130' INT
  trap 'exit 143' TERM
  workspan_install_state "$ws_install_run/status" undoing
  while IFS= read -r operation; do
    if ! workspan_install_undo_operation "$ws_install_run/operations/$operation"; then
      echo "undo conflict: $operation; preserved target and backup" >&2
      failed=1
    fi
  done < <(find "$ws_install_run/operations" -mindepth 1 -maxdepth 1 -type d -exec basename {} \; | sort -r)
  if [ -f "$ws_install_run/retained" ]; then
    echo "Retained external effects (not rolled back):" >&2
    cat "$ws_install_run/retained" >&2
    failed=1
  fi
  if [ "$failed" = 1 ]; then workspan_install_state "$ws_install_run/status" conflicted; return 2; fi
  workspan_install_state "$ws_install_run/status" undone
}
