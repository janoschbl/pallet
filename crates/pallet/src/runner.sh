#!/usr/bin/env bash
# Runs inside the microVM as uid 1000 with the game mounted at $ROOT. Needs only
# bash, coreutils, sed and awk, which every runtime image has.
set -uo pipefail
ROOT="${PALLET_ROOT:-/home/container}"
cd "$ROOT" || exit 64
STARTED=$SECONDS CHILD='' OTHERS=() MIRROR='' TTY='' WINDOWS=''
SERVER_MEMORY="${SERVER_MEMORY:-1792}"
HEAP_MB=$((SERVER_MEMORY * 3 / 4))
RANDOM_HEX="$(od -An -N16 -tx1 /dev/urandom | tr -d ' \n')"
RUNTIME_CONTROL_SECRET="${RUNTIME_CONTROL_SECRET:-}" RUNTIME_PLAYER_SECRET="${RUNTIME_PLAYER_SECRET:-}"

say() { printf '[pallet] %s\n' "$*"; }
die() { say "error: $*" >&2; exit 64; }

# ---- values ----
need_int() {
  local v="${!1:-}" n
  [[ $v =~ ^-?[0-9]{1,18}$ ]] || die "$1 must be a whole number"
  n=$((10#${v#-})); [[ $v != -* ]] || n=$((-n))
  (( n >= $2 && n <= $3 )) || die "$1 must be between $2 and $3"
}
need_bool() {
  case "${!1:-}" in
    true | 1) printf -v "$1" true ;;
    false | 0) printf -v "$1" false ;;
    *) die "$1 must be true or false" ;;
  esac
}
need_text() {
  local v="${!1:-}"
  (( ${#v} <= $2 )) || die "$1 is longer than $2 characters"
  [[ ! $v =~ [[:cntrl:]] ]] || die "$1 contains control characters"
  [[ $3 != word || $v =~ ^[A-Za-z0-9._-]*$ ]] || die "$1 may only hold letters, digits, dots, dashes and underscores"
}
need_choice() {
  local n="$1" c; shift
  for c; do [[ ${!n} == "$c" ]] && return; done
  die "$n must be one of: $*"
}
# Escape for a double-quoted string in JSON and in most config files.
esc() { local v="${1//\\/\\\\}"; printf '%s' "${v//\"/\\\"}"; }
read_value() {
  local v
  [[ -f $2 ]] || die "$2 is missing from the game files"
  v="$(sed -nE "s"$'\x01'"^.*$3.*\$"$'\x01'"\\1"$'\x01'"p" "$2" | head -n 1)"
  printf -v "$1" '%s' "${v%$'\r'}"
}

# ---- files ----
put() {
  [[ $1 == create && -s $2 ]] && return
  mkdir -p -- "$(dirname -- "$2")"
  printf '%s\n' "$3" > "$2.new" && chmod 0600 "$2.new" && mv -f -- "$2.new" "$2" || die "could not write $2"
}
# edit STYLE FILE SECTION KEY VALUE [KEY VALUE ...]: set the keys, keep the rest.
edit() {
  local style="$1" file="$2" section="$3" n=0 e=()
  shift 3
  while (( $# )); do n=$((n + 1)); e+=("K$n=$1" "V$n=$2"); shift 2; done
  mkdir -p -- "$(dirname -- "$file")"
  [[ -e $file ]] || : > "$file"
  env "${e[@]}" COUNT="$n" STYLE="$style" SECTION="$section" awk '
    function norm(s) { gsub(/^[ \t\r]+|[ \t\r]+$/, "", s); return tolower(s) }
    function line(i) { return K[i] sep V[i] }
    function rest(  i) { for (i = 1; i <= n; i++) if (!seen[i]) { print line(i); seen[i] = 1 } }
    BEGIN {
      n = ENVIRON["COUNT"] + 0; style = ENVIRON["STYLE"]; want = norm(ENVIRON["SECTION"])
      sep = style == "key: value" ? ": " : style == "key value" ? " " : "="
      for (i = 1; i <= n; i++) { K[i] = ENVIRON["K" i]; V[i] = ENVIRON["V" i]; L[i] = tolower(K[i]) }
      inside = want == ""
      value = "(\"([^\"\\\\]|\\\\.)*\"|-?[0-9][0-9.eE+-]*|true|false|null)"
    }
    style == "json" {
      out = $0
      for (i = 1; i <= n; i++)
        if (!seen[i] && match(out, "\"" K[i] "\"[ \t]*:[ \t]*" value)) {
          hit = substr(out, RSTART, RLENGTH); match(hit, "^\"" K[i] "\"[ \t]*:[ \t]*"); head = substr(hit, 1, RLENGTH)
          match(out, "\"" K[i] "\"[ \t]*:[ \t]*" value)
          out = substr(out, 1, RSTART - 1) head V[i] substr(out, RSTART + RLENGTH); seen[i] = 1
        }
      print out; next
    }
    # One long line of `Key=value` pairs in brackets, as Unreal writes structs.
    style == "inline" && inside && /=\(/ && !done {
      out = $0
      for (i = 1; i <= n; i++) {
        if (match(out, "[(,][ \t]*" K[i] "=(\"([^\"\\\\]|\\\\.)*\"|[^,()]*)")) {
          hit = substr(out, RSTART, RLENGTH); head = substr(hit, 1, index(hit, "="))
          out = substr(out, 1, RSTART - 1) head V[i] substr(out, RSTART + RLENGTH)
        } else add = add K[i] "=" V[i] ","
      }
      if (add != "") {
        at = index(out, "=("); tail = substr(out, at + 2)
        if (tail ~ /^[ \t]*\)/) sub(/,$/, "", add)
        out = substr(out, 1, at + 1) add tail
      }
      print out; done = 1; next
    }
    want != "" && /^[ \t]*\[.*\][ \t\r]*$/ {
      if (inside && style != "inline") rest()
      h = norm($0); h = norm(substr(h, 2, length(h) - 2)); inside = h == want; if (inside) found = 1
      print; next
    }
    {
      if (inside) {
        key = $0
        if (style == "key: value") sub(/:.*/, "", key)
        else if (style == "key value") {
          # A key may be several words, such as `set sv_hostname`.
          gsub(/[ \t]+/, " ", key); key = norm(key); word = key; sub(/ .*/, "", word)
          for (i = 1; i <= n; i++) if (index(key " ", L[i] " ") == 1) word = L[i]
          key = word
        }
        else if (key ~ /=/) sub(/=.*/, "", key)
        else key = ""
        key = norm(key)
        for (i = 1; i <= n; i++) if (key != "" && key == L[i]) { if (!seen[i]) print line(i); seen[i] = 1; next }
      }
      print
    }
    END {
      if (style == "json") { for (i = 1; i <= n; i++) if (!seen[i]) { print "no key " K[i] > "/dev/stderr"; exit 3 } }
      else if (style == "inline") { if (!done) { print "no line with =( to change" > "/dev/stderr"; exit 3 } }
      else if (want == "" || inside) rest()
      else if (!found) { print ""; print "[" ENVIRON["SECTION"] "]"; rest() }
    }' "$file" > "$file.new" || { rm -f -- "$file.new"; die "could not update $file"; }
  cat -- "$file.new" > "$file" && rm -f -- "$file.new"
}

# ---- Windows servers ----
wine_setup() {
  WINDOWS=wineserver
  mkdir -p .steamcmd/xdg-runtime .windows-prefix; chmod 0700 .steamcmd/xdg-runtime
  export XDG_RUNTIME_DIR="$ROOT/.steamcmd/xdg-runtime" WINEPREFIX="$ROOT/.windows-prefix" WINEARCH=win64 WINEDEBUG="${WINEDEBUG:--all}"
  # A game's own overrides come last, where Wine lets them win.
  export WINEDLLOVERRIDES="mscoree=d;mshtml=d${WINEDLLOVERRIDES:+;$WINEDLLOVERRIDES}"
  unset DISPLAY XAUTHORITY LD_PRELOAD
  local version mark=.windows-prefix/.steamcmd-windows-runtime
  version="$(wine --version 2>/dev/null | head -n 1)"
  [[ -n $version ]] || die 'Wine does not start in this runtime'
  if [[ ! -s .windows-prefix/system.reg ]]; then
    say "building a Windows prefix with $version"
    wine wineboot --init > /dev/null 2>&1 || die 'could not build the Windows prefix'
    wineserver -w
  elif [[ "$(head -n 1 "$mark" 2>/dev/null)" != "$version" ]]; then
    say "updating the Windows prefix to $version"
    wine wineboot --update > /dev/null 2>&1 || die 'could not update the Windows prefix'
    wineserver -w
  fi
  printf '%s\n' "$version" > "$mark"
}
proton_setup() {
  local bin; bin="$(command -v proton)" || die 'Proton is missing from this runtime'
  mkdir -p .steam/steam ".proton-prefix/$1" .steamcmd/xdg-runtime; chmod 0700 .steamcmd/xdg-runtime
  export XDG_RUNTIME_DIR="$ROOT/.steamcmd/xdg-runtime" WINEDEBUG="${WINEDEBUG:--all}"
  export STEAM_COMPAT_CLIENT_INSTALL_PATH="$ROOT/.steam/steam" STEAM_COMPAT_DATA_PATH="$ROOT/.proton-prefix/$1"
  export SteamAppId="$1" SteamGameId="$1"
  unset DISPLAY XAUTHORITY LD_PRELOAD
  WINDOWS="$(dirname -- "$bin")/files/bin/wineserver"
}

# ---- talking to the server ----
packet() { # ID TYPE TEXT as one Source RCON packet
  local LC_ALL=C n hex; n=$((${#3} + 10))
  hex="$(printf '%s' "$3" | od -An -v -tx1 | tr -d ' \n' | sed 's/../\\x&/g')"
  le() { printf '\\x%02x\\x%02x\\x%02x\\x%02x' $(($1 & 255)) $(($1 >> 8 & 255)) $(($1 >> 16 & 255)) $(($1 >> 24 & 255)); }
  printf "$(le $n)$(le "$1")$(le "$2")$hex\\x00\\x00" >&9
}
number() { timeout 8 dd bs=1 count=4 <&9 2>/dev/null | od -An -td4 | tr -d ' \n'; }
rcon() { # PORT COMMAND
  local n id type
  { exec 9<>"/dev/tcp/127.0.0.1/$1"; } 2>/dev/null || return 1
  packet 1 3 "$RUNTIME_CONTROL_SECRET"
  while :; do
    n="$(number)"; id="$(number)"; type="$(number)"
    [[ $n =~ ^[0-9]+$ && $n -ge 10 && $n -lt 65536 ]] || { exec 9>&-; return 1; }
    timeout 8 dd bs=1 count=$((n - 8)) <&9 > /dev/null 2>&1
    [[ $type == 2 ]] && break
  done
  [[ $id == 1 ]] || { exec 9>&-; say 'the server refused the RCON password'; return 1; }
  packet 2 2 "$2"
  n="$(number)"
  if [[ $n =~ ^[0-9]+$ && $n -ge 10 && $n -lt 65536 ]]; then
    number > /dev/null; number > /dev/null
    timeout 8 dd bs=1 count=$((n - 8)) <&9 2>/dev/null | tr -d '\0'; echo
  fi
  exec 9>&-
}
tcp_send() { { exec 9<>"/dev/tcp/127.0.0.1/$1"; } 2>/dev/null && { printf '%s\r\n' "$2" >&9; sleep 1; exec 9>&-; }; }
unix_script() { # scripts saved with Windows line endings do not start on Linux
  local dir="$1" f first; shift
  for f in "$@"; do
    # The arguments count too: with a terminal or Wine, the script is not the first word.
    for f in $f; do
      [[ $f == ./* ]] || continue
      [[ -f $dir/$f ]] || continue
      IFS= read -r first < <(head -c 200 -- "$dir/$f" | tr -d '\0') || true
      [[ $first == '#!'*$'\r' ]] && { sed -i 's/\r$//' -- "$dir/$f"; say "fixed the line endings of $f"; }
    done
  done
  return 0
}
queried() { # true when something answers a Steam query on UDP port $1
  local got host own="${PALLET_IP%%/*}"
  # Source servers do not answer the loopback address, so ask the VM's own address too.
  for host in 127.0.0.1 $own; do
    { exec 8<>"/dev/udp/$host/$1"; } 2>/dev/null || continue
    printf '\xff\xff\xff\xffTSource Engine Query\x00' >&8 2>/dev/null
    got="$(timeout 1 dd bs=1400 count=1 <&8 2>/dev/null | od -An -N5 -tx1 | tr -d ' \n')"
    exec 8>&-
    [[ $got == ffffffff4[19] ]] && return 0
  done
  return 1
}
sockets() { # "udp/8211" per open port
  awk 'FNR > 1 { p = FILENAME ~ /udp/ ? "udp" : "tcp"
    if ((p == "udp" && $4 == "07") || (p == "tcp" && $4 == "0A")) { n = split($2, a, ":"); print p, a[n], a[1] } }' \
    /proc/net/udp /proc/net/udp6 /proc/net/tcp /proc/net/tcp6 2>/dev/null |
    while read -r p hex addr; do [[ $addr == 0100007F ]] && p="local-$p"; echo "$p/$((16#$hex))"; done | sort -u
}
announce_ready() {
  say "ready after $((SECONDS - STARTED)) s ($1)"
  # The line older Pallet nodes wait for.
  echo "SteamCMD runtime: gameplay listener ready on port $SERVER_PORT"
}
watch_ready() {
  local seen=' ' s ready='' until=0
  while kill -0 "$CHILD" 2>/dev/null; do
    while read -r s; do
      [[ $seen == *" $s "* || ${s#*/} -ge 32768 ]] && continue
      seen+="$s "; say "listening $s"
    done < <(sockets)
    if [[ -z $ready ]]; then
      case "${READY[0]}" in
        port) [[ $seen == *"/${READY[1]} "* ]] && ready="port ${READY[1]} is open" ;;
        query) queried "${READY[1]}" && ready="answers queries on ${READY[1]}" ;;
        log) [[ -e /tmp/pallet-ready ]] && ready='the log says so' ;;
      esac
      [[ -n $ready ]] && { announce_ready "$ready"; until=$((SECONDS + 60)); }
    elif (( SECONDS > until )); then return
    fi
    sleep 1
  done
}

# ---- processes ----
prepare() { # DIR FILE TIMEOUT COMMAND...
  local dir="$1" file="$2" end=$((SECONDS + $3)) pid; shift 3
  [[ -s $file ]] && return
  [[ -n $TTY ]] && set -- script -qefc "$(printf '%q ' "$@")" /dev/null
  say "first start: creating $file"
  set -m; (cd -- "$dir" && exec "$@") < /dev/null & pid=$!; set +m
  while kill -0 "$pid" 2>/dev/null && [[ ! -s $file ]] && (( SECONDS < end )); do sleep 1; done
  end=$((SECONDS + 15)); while kill -0 "$pid" 2>/dev/null && (( SECONDS < end )); do sleep 1; done
  finish "$pid" INT 20
  [[ -n $WINDOWS ]] && timeout 20 "$WINDOWS" -k 2>/dev/null
  [[ -s $file ]] || die "the first start did not create $file"
}
finish() { # PID SIGNAL SECONDS: signal the process group, then insist
  local sig end inner='' p
  # `script` gives the server a session of its own, so a signal to our group would miss it.
  [[ -n $TTY ]] && inner="$(awk -v up="$1" '/^Pid:/ { id = $2 } /^PPid:/ && $2 == up { print id }' /proc/[0-9]*/status 2>/dev/null)"
  for sig in "$2" TERM KILL; do
    kill -0 -- "-$1" 2>/dev/null || return 0
    for p in $inner; do kill -"$sig" -- "-$p" 2>/dev/null; done
    [[ -z $inner || $sig == KILL ]] && kill -"$sig" -- "-$1" 2>/dev/null
    end=$((SECONDS + $3)); while kill -0 -- "-$1" 2>/dev/null && (( SECONDS < end )); do sleep 0.2; done
    set -- "$1" TERM 10
  done
}
also() { local dir="$1"; shift; set -m; (cd -- "$dir" && exec "$@") < /dev/null & OTHERS+=("$!"); set +m; }
send() {
  case "${STOP[0]}" in
    console) printf '%s\n' "$1" >&4 ;;
    rcon) rcon "${STOP[4]}" "$1" ;;
    tcp) tcp_send "${STOP[4]}" "$1" ;;
    *) say 'this server takes no console commands' ;;
  esac
}
stop_server() {
  local end sent=1; say 'stopping'
  [[ -n ${STOP[2]} ]] && { send "${STOP[2]}"; sleep 3; }
  if [[ ${STOP[0]} == signal ]]; then finish "$CHILD" "${STOP[1]}" "${STOP[3]}"; return; fi
  send "${STOP[1]}" || sent=0
  if (( sent )); then
    end=$((SECONDS + STOP[3])); while kill -0 "$CHILD" 2>/dev/null && (( SECONDS < end )); do sleep 0.2; done
  else say 'the stop command did not get through, sending a signal'; fi
  finish "$CHILD" INT 30
}
follow() { # Print the log file. A name with a * is a new file on every start.
  local f IFS=
  [[ $MIRROR == *'*'* ]] || exec tail -n 0 -F -- "$MIRROR"
  while sleep 0.5; do
    for f in $MIRROR; do [[ $f -nt /tmp/pallet-start ]] && exec tail -n +1 -F -- "$f"; done
  done
}
serve() { # DIR COMMAND...
  local dir="$1" line part='' rc=0 stop='' in=/dev/null; shift
  [[ -n $TTY ]] && set -- script -qefc "$(printf '%q ' "$@")" /dev/null
  rm -f /tmp/pallet-ready
  if [[ ${STOP[0]} == console ]]; then
    in="$(mktemp -u /tmp/pallet-in.XXXXXX)"; mkfifo -m 600 "$in"; exec 4<>"$in"
  fi
  unix_script "$dir" "$@"
  # Into a pipe most programs write in blocks of 4 KB, and the line we wait for could stay in there.
  [[ ${READY[0]} == log && -z $TTY && -z $WINDOWS ]] && set -- stdbuf -oL -eL "$@"
  local reader='' end
  if [[ ${READY[0]} == log ]]; then
    # Ours and not the server's child: `script` would wait for it at the end.
    exec 5> >(tee >(grep -m1 -E -- "${READY[1]}" > /dev/null && : > /tmp/pallet-ready; cat > /dev/null)); reader=$!
  fi
  : > /tmp/pallet-start
  # Job control gives the server its own process group and keeps SIGINT deliverable.
  set -m
  if [[ ${READY[0]} == log ]]; then
    (cd -- "$dir" && exec "$@") < "$in" >&5 2>&1 5>&- &
  else
    (cd -- "$dir" && exec "$@") < "$in" &
  fi
  CHILD=$!
  set +m
  trap 'stop=1' INT TERM
  if [[ -n $MIRROR ]]; then
    mkdir -p -- "$(dirname -- "$MIRROR")"; [[ $MIRROR == *'*'* ]] || : >> "$MIRROR"
    # The ready line may be in this file only.
    if [[ -n $reader ]]; then follow >&5 2>/dev/null 5>&- &
    else follow 2>/dev/null &
    fi
    OTHERS+=("$!")
  fi
  [[ -n $reader ]] && exec 5>&-
  watch_ready & local watcher=$!
  while [[ -z $stop ]] && kill -0 "$CHILD" 2>/dev/null; do
    if IFS= read -r -t 1 line; then
      line="$part$line" part=''
      case "${line%$'\r'}" in
        __pallet_stop__ | __steamcmd_stop__) stop=1 ;;
        *) send "${line%$'\r'}" ;;
      esac
    elif (( $? > 128 )); then part+="$line"  # timed out in the middle of a line
    else sleep 1
    fi
  done
  [[ -n $stop ]] && stop_server
  wait "$CHILD" 2>/dev/null || rc=$?
  local p; for p in "${OTHERS[@]}"; do kill -INT -- "-$p" 2>/dev/null || kill "$p" 2>/dev/null; done
  [[ -n $WINDOWS ]] && timeout 30 "$WINDOWS" -k 2>/dev/null
  kill "$watcher" 2>/dev/null
  end=$((SECONDS + 3)); while [[ -n $reader ]] && kill -0 "$reader" 2>/dev/null && (( SECONDS < end )); do sleep 0.1; done
  if [[ -n $stop ]]; then say "stopped (code $rc)"; exit 0; fi
  say "the server ended by itself (code $rc)"
  exit "$rc"
}
