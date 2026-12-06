#!/bin/sh
# description: Set up this repo for workspan: write .bn/jobs build, publish, image and ship scripts from its manifests
# usage: setup-workspan [-n|--dry-run] [-f|--force] [--mcp claude|copilot]
#
# Reads the manifests at the repo root (Cargo.toml, package.json, *.sln/*.csproj, pyproject.toml,
# go.mod, Makefile, Dockerfile, Dockerfile.<name>, <name>.Dockerfile) and writes the matching committed jobs:
#
#   build.sh    the native build                      workspan build
#   publish.sh  upload to the package registry        workspan build publish [--yes]
#   image.sh    container image build, push opt-in    workspan build image [--push]
#   ship.sh     copy the build to another machine     workspan build ship <machine> [dest] [--then 'cmd']
#
# Anything that leaves the machine is opt-in in the generated script: publish is a dry run until
# --yes, image only builds until --push, ship needs the machine named. Existing scripts are kept
# unless -f. --mcp also wires the workspan MCP server and instructions for that harness. Entire
# capture is not touched: it needs an approved private destination (see the setup-workspan skill).
set -eu

dry=0
force=0
mcp=""
while [ $# -gt 0 ]; do
  case $1 in
    -n|--dry-run) dry=1; shift ;;
    -f|--force) force=1; shift ;;
    --mcp) mcp=${2:?--mcp needs claude or copilot}; shift 2 ;;
    -h|--help) sed -n 's/^# usage: /usage: /p' "$0"; exit 0 ;;
    *) echo "setup-workspan: unknown argument: $1" >&2; exit 2 ;;
  esac
done
case $mcp in ""|claude|copilot) ;; *) echo "setup-workspan: --mcp takes claude or copilot" >&2; exit 2 ;; esac

root=$(git rev-parse --show-toplevel 2>/dev/null) || { echo "setup-workspan: not inside a git worktree" >&2; exit 2; }
cd "$root"
# A pool slot's directory name is not the repo name; the shared git dir is.
repo=$(basename "$(git rev-parse --path-format=absolute --git-common-dir)" .git)
[ "$repo" != "" ] && [ "$repo" != ".git" ] || repo=$(basename "$root")
# Names below are pasted into the generated scripts, so a file name must not carry shell syntax.
safe_names() { grep -E '^[A-Za-z0-9._/-]+$' || true; }
repo=$(printf '%s\n' "$repo" | safe_names)
[ -n "$repo" ] || { echo "setup-workspan: repo name has characters a script cannot hold safely" >&2; exit 2; }
jobs=.bn/jobs

build=""     # build.sh body
publish=""   # publish.sh body
artifact=""  # what ship.sh copies
found=""

add() { eval "$1=\"\${$1}\$2
\""; }

# --- detect -------------------------------------------------------------------------------------

if [ -f Cargo.toml ]; then
  found="$found cargo"
  locked=""; [ -f Cargo.lock ] && locked=" --locked"
  add build "cargo build --release$locked"
  if ! grep -Eq '^[[:space:]]*publish[[:space:]]*=[[:space:]]*false' Cargo.toml; then
    add publish 'if [ "$yes" = 1 ]; then cargo publish'"$locked"' "$@"; else cargo publish --dry-run'"$locked"' "$@"; fi'
  fi
  artifact=${artifact:-target/release}
fi

if [ -f package.json ]; then
  found="$found node"
  if [ -f pnpm-lock.yaml ]; then pm=pnpm; install="pnpm install --frozen-lockfile"
  elif [ -f yarn.lock ]; then pm=yarn; install="yarn install --immutable || yarn install --frozen-lockfile"
  elif [ -f bun.lock ] || [ -f bun.lockb ]; then pm=bun; install="bun install --frozen-lockfile"
  else pm=npm; install="npm ci"; fi
  add build "[ -d node_modules ] || { $install; }"
  if grep -Eq '"build"[[:space:]]*:' package.json; then add build "$pm run build"; fi
  if ! grep -Eq '"private"[[:space:]]*:[[:space:]]*true' package.json; then
    add publish 'if [ "$yes" = 1 ]; then npm publish "$@"; else npm publish --dry-run "$@"; fi'
  fi
  for d in dist build out; do [ -d "$d" ] && { artifact=${artifact:-$d}; break; }; done
  artifact=${artifact:-dist}
fi

sln=$(find . -maxdepth 2 \( -name '*.sln' -o -name '*.slnx' \) -not -path './node_modules/*' 2>/dev/null | safe_names | head -n 1)
[ -n "$sln" ] || sln=$(find . -maxdepth 2 -name '*.csproj' -not -path './node_modules/*' 2>/dev/null | safe_names | head -n 1)
if [ -n "$sln" ]; then
  found="$found dotnet"
  sln=${sln#./}
  add build "dotnet build \"$sln\" -c Release"
  add publish "dotnet pack \"$sln\" -c Release -o artifacts/nupkg"
  add publish 'if [ "$yes" = 1 ]; then dotnet nuget push "artifacts/nupkg/*.nupkg" --source "${NUGET_SOURCE:-https://api.nuget.org/v3/index.json}" --api-key "${NUGET_API_KEY:?set NUGET_API_KEY}" --skip-duplicate; else ls artifacts/nupkg; fi'
  artifact=${artifact:-artifacts}
fi

if [ -f pyproject.toml ]; then
  found="$found python"
  add build "python3 -m build"
  add publish 'python3 -m twine check dist/*'
  add publish 'if [ "$yes" = 1 ]; then python3 -m twine upload "$@" dist/*; fi'
  artifact=${artifact:-dist}
fi

if [ -f go.mod ]; then
  found="$found go"
  add build "mkdir -p bin && go build -o bin/ ./..."
  artifact=${artifact:-bin}
fi

if [ -z "$build" ] && [ -f Makefile ]; then
  found="$found make"
  add build "make"
fi

dockerfiles=$(ls Dockerfile Dockerfile.* ./*.Dockerfile ./*.dockerfile 2>/dev/null | sed 's|^\./||' | safe_names | tr '\n' ' ' | sed 's/ $//')
[ -n "$dockerfiles" ] && found="$found docker"

if [ -z "$found" ]; then
  echo "setup-workspan: no manifest at $root (Cargo.toml, package.json, *.sln, pyproject.toml, go.mod, Makefile, Dockerfile)" >&2
  exit 1
fi
echo "setup-workspan: $repo — detected:$found"

# --- write --------------------------------------------------------------------------------------

header() { # name purpose
  printf '#!/bin/sh\n# %s — %s\n# Written by `workspan cmd setup-workspan`; edit freely, it will not be overwritten without -f.\nset -eu\ncd "$(git rev-parse --show-toplevel)"\n' "$repo" "$1"
}

emit() { # file body
  f=$jobs/$1
  if [ -e "$f" ] && [ "$force" = 0 ]; then echo "  kept   $f (exists; -f to replace)"; return; fi
  if [ "$dry" = 1 ]; then echo "  would write $f:"; printf '%s\n' "$2" | sed 's/^/    | /'; return; fi
  mkdir -p "$jobs"
  printf '%s\n' "$2" > "$f"
  chmod +x "$f"
  echo "  wrote  $f"
}

if [ -n "$build" ]; then
  emit build.sh "$(header 'native build. Run: workspan build')
$build"
fi

if [ -n "$publish" ]; then
  emit publish.sh "$(header 'upload to the package registry. Run: workspan build publish [--yes] [args...]')
# Dry run unless --yes; other arguments go to the publish tool.
yes=0
if [ \"\${1:-}\" = --yes ]; then yes=1; shift; fi
$publish
[ \"\$yes\" = 1 ] || echo 'publish: dry run only; rerun with --yes to upload' >&2"
fi

if [ -n "$dockerfiles" ]; then
  emit image.sh "$(header 'container image. Run: workspan build image [--push] [tag]')
# Builds \${IMAGE:-<name>}:<tag> from \${DOCKERFILE:-${dockerfiles%% *}} (one of: $dockerfiles).
# <name> is $repo, suffixed for a named Dockerfile (Dockerfile.api -> $repo-api); the tag defaults to
# the short commit. --push uploads it; IMAGE must then name a registry, e.g. IMAGE=ghcr.io/owner/$repo.
push=0
if [ \"\${1:-}\" = --push ]; then push=1; shift; fi
file=\${DOCKERFILE:-${dockerfiles%% *}}
case \$file in
  Dockerfile) name=$repo ;;
  Dockerfile.*) name=$repo-\${file#Dockerfile.} ;;
  *) name=$repo-\${file%.*} ;;
esac
image=\${IMAGE:-\$name}
tag=\${1:-\$(git rev-parse --short HEAD)}
docker build -f \"\$file\" -t \"\$image:\$tag\" -t \"\$image:latest\" .
if [ \"\$push\" = 1 ]; then
  case \$image in */*) ;; *) echo \"image: set IMAGE to a registry path before --push\" >&2; exit 2 ;; esac
  docker push \"\$image:\$tag\"
  docker push \"\$image:latest\"
else
  echo \"image: built \$image:\$tag; --push to upload\" >&2
fi"
fi

if [ -n "$artifact" ]; then
  emit ship.sh "$(header 'copy the build to another machine. Run: workspan build ship <machine> [dest] [--then cmd]')
# <machine> is an ssh host (a \`workspan machine tunnels\` nickname works). Copies
# \${SHIP_PATH:-$artifact}/ to [dest] (default ~/apps/$repo) without deleting anything there, then
# runs --then's command in dest over ssh, e.g. --then 'systemctl --user restart $repo'.
machine=\${1:?usage: ship <machine> [dest] [--then cmd]}; shift
dest=apps/$repo
then_cmd=\"\"
while [ \$# -gt 0 ]; do
  case \$1 in
    --then) then_cmd=\${2:?--then needs a command}; shift 2 ;;
    *) dest=\$1; shift ;;
  esac
done
src=\${SHIP_PATH:-$artifact}
[ -e \"\$src\" ] || { echo \"ship: \$src missing; run workspan build first\" >&2; exit 1; }
ssh \"\$machine\" mkdir -p \"\$dest\"
rsync -az \"\$src\"/ \"\$machine:\$dest/\"
echo \"ship: \$src -> \$machine:\$dest\" >&2
[ -z \"\$then_cmd\" ] || ssh \"\$machine\" \"cd \$dest && \$then_cmd\""
fi

if [ -n "$mcp" ]; then
  if [ "$dry" = 1 ]; then echo "  would run: workspan setup mcp init $mcp"
  else workspan setup mcp init "$mcp"; fi
fi

[ "$dry" = 1 ] || echo "next: run 'workspan build' to try it, then commit $jobs"
