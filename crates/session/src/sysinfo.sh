# Prints one JSON object describing this PC, for the system_info tool.
#
# The names are those of sysinfo.ps1, as far as Linux has something to put
# there. Everything comes from /proc, /sys, os-release and a few programs every
# distribution has (df, stat, date, uname); ip, lspci and systemctl are used if
# they are there. Each section runs on its own: when one fails, its key is null
# (or an empty array) and "errors" names it. Dates are ISO 8601, sizes are GB
# with one decimal.
#
# Every program that may hang (df on a dead network drive, systemctl) gets a
# few seconds, so that the whole run stays well under the caller's 60 s.
# Values are put into the JSON by q, n and list only, which make it valid
# whatever they contain.
shopt -s nullglob
shopt -u patsub_replacement 2>/dev/null

# A string.
q() {
  local s=$1 i c u
  s=${s//\\/\\\\}
  s=${s//\"/\\\"}
  if [[ $s == *[[:cntrl:]]* ]]; then
    for ((i = 1; i < 32; i++)); do
      printf -v c "\\x$(printf %02x "$i")"
      printf -v u '\\u%04x' "$i"
      s=${s//"$c"/$u}
    done
  fi
  printf '"%s"' "$s"
}

# A string, or null if it is empty.
qn() { if [[ -n $1 ]]; then q "$1"; else printf null; fi; }

# A whole number, or null.
n() { if [[ $1 =~ ^-?(0|[1-9][0-9]{0,17})$ ]]; then printf %s "$1"; else printf null; fi; }

# Bytes as GB with one decimal, or null.
gb() {
  [[ $1 =~ ^(0|[1-9][0-9]{0,16})$ ]] || { printf null; return; }
  local t=$((($1 * 10 + (1 << 29)) >> 30))
  printf %s "$((t / 10)).$((t % 10))"
}

# The arguments as an array of strings.
list() {
  local a sep=
  printf '['
  for a; do printf %s "$sep"; q "$a"; sep=,; done
  printf ']'
}

# The first line of a file, without blanks around it; nothing if there is none.
line() {
  local l=
  [[ -r $1 ]] && IFS=$' \t' read -r l 2>/dev/null <"$1"
  printf %s "$l"
}

# The value of NAME=VALUE in the file $1, without quotes.
field() {
  local l
  [[ -r $1 ]] || return
  while IFS= read -r l || [[ -n $l ]]; do
    [[ $l == "$2="* ]] || continue
    l=${l#*=}
    [[ $l == \"*\" || $l == \'*\' ]] && l=${l:1:${#l}-2}
    printf %s "$l"
    return
  done <"$1"
}

# Runs a program for a few seconds at the most.
limited() { if command -v timeout >/dev/null; then timeout 6 "$@"; else "$@"; fi; }

iso() {
  [[ $1 =~ ^[1-9][0-9]*$ ]] || return
  local t
  t=$(date -d "@$1" +%Y-%m-%dT%H:%M:%S%z 2>/dev/null) && printf %s "${t:0:22}:${t:22}"
}

# --- Sections ---

os() {
  local f=/etc/os-release up= boot= l locale
  [[ -r $f ]] || f=/usr/lib/os-release
  IFS=' .' read -r up _ </proc/uptime
  while read -r l boot; do [[ $l == btime ]] && break; done </proc/stat
  for l in /etc/locale.conf /etc/default/locale; do
    [[ -z $locale ]] && locale=$(field "$l" LANG)
  done
  printf '{"caption":'; qn "$(field "$f" PRETTY_NAME)"
  printf ',"version":'; qn "$(field "$f" VERSION_ID)"
  printf ',"build":'; q "$(uname -r)"
  printf ',"display_version":'; qn "$(field "$f" VERSION)"
  printf ',"install_date":'; qn "$(iso "$(stat -c %W / 2>/dev/null)")"
  printf ',"last_boot":'; qn "$(iso "$boot")"
  printf ',"uptime_hours":'
  if [[ $up =~ ^[0-9]+$ ]]; then printf %s "$((up / 3600)).$((up % 3600 / 360))"; else printf null; fi
  printf ',"locale":'; qn "$locale"
  printf ',"architecture":'; q "$(uname -m)"
  printf '}'
}

computer() {
  local d=/sys/class/dmi/id model
  model=$(line $d/product_name)
  [[ -z $model && -r /proc/device-tree/model ]] && model=$(tr -d '\0' </proc/device-tree/model)
  printf '{"manufacturer":'; qn "$(line $d/sys_vendor)"
  printf ',"model":'; qn "$model"
  printf ',"bios_version":'; qn "$(line $d/bios_version)"
  printf ',"serial":'; qn "$(line $d/product_serial)"
  printf '}'
}

cpu() {
  local key value name= logical=0 socket=0
  local -A cores=()
  while IFS=: read -r key value; do
    key=${key%%$'\t'*} value=${value# }
    case $key in
      processor) logical=$((logical + 1)) ;;
      'model name' | Model | Hardware) [[ -z $name ]] && name=$value ;;
      'physical id') socket=$value ;;
      'core id') cores[$socket/$value]=1 ;;
    esac
  done </proc/cpuinfo
  [[ $logical -gt 0 ]] || return 1
  printf '{"name":'; qn "$name"
  # Some systems do not tell the cores apart.
  printf ',"cores":'; if [[ ${#cores[@]} -gt 0 ]]; then n ${#cores[@]}; else printf null; fi
  printf ',"logical":'; n "$logical"
  printf '}'
}

memory() {
  local key value total= free=
  while read -r key value _; do
    case $key in
      MemTotal:) total=$((value * 1024)) ;;
      MemAvailable:) free=$((value * 1024)) ;;
    esac
  done </proc/meminfo
  [[ -n $total ]] || return 1
  printf '{"total_gb":'; gb "$total"
  printf ',"free_gb":'; gb "$free"
  printf '}'
}

disks() {
  local out dev type size used free use mount sep=
  local -A seen=()
  # -l is not in every df; without it network drives may be slow.
  out=$(limited df -PkTl 2>/dev/null)
  [[ -n $out ]] || out=$(limited df -PkT 2>/dev/null)
  [[ -n $out ]] || return 1
  printf '['
  while read -r dev type size used free use mount; do
    [[ $size =~ ^[0-9]+$ && $free =~ ^[0-9]+$ && $size -gt 0 && -d $mount ]] || continue
    if [[ $mount != / ]]; then
      # What is no disk, and disks inside of files.
      case $type in
        *tmpfs | overlay | squashfs | efivarfs | fuse.* | iso9660 | ramfs | erofs) continue ;;
      esac
      [[ -z ${seen[$dev]} ]] || continue
    fi
    seen[$dev]=1
    printf %s "$sep"; sep=,
    printf '{"drive":'; q "$mount"
    printf ',"device":'; q "$dev"
    printf ',"filesystem":'; q "$type"
    printf ',"size_gb":'; gb $((size * 1024))
    printf ',"free_gb":'; gb $((free * 1024))
    printf '}'
  done < <(printf '%s\n' "$out")
  printf ']'
}

gpus() {
  local d name driver version sep=
  printf '['
  for d in /sys/bus/pci/devices/*; do
    [[ $(line "$d/class") == 0x03* ]] || continue
    name=
    command -v lspci >/dev/null && name=$(limited lspci -s "${d##*/}" 2>/dev/null) && name=${name#*: }
    [[ -n $name ]] || name="PCI $(line "$d/vendor"):$(line "$d/device")"
    driver= version=
    [[ -e $d/driver ]] && driver=$(readlink "$d/driver") && driver=${driver##*/}
    [[ -n $driver ]] && version=$(line "/sys/module/$driver/version")
    printf %s "$sep"; sep=,
    printf '{"name":'; q "$name"
    printf ',"driver":'; qn "$driver"
    printf ',"driver_version":'; qn "$version"
    printf '}'
  done
  printf ']'
}

network() {
  local d i l a sep= dns=() ips gateway f=/etc/resolv.conf
  # The resolver on this PC itself is not the answer.
  grep -q '^nameserver 127\.0\.0\.53' $f 2>/dev/null && [[ -r /run/systemd/resolve/resolv.conf ]] && f=/run/systemd/resolve/resolv.conf
  [[ -r $f ]] && while read -r l a _; do [[ $l == nameserver ]] && dns+=("$a"); done <$f
  printf '['
  for d in /sys/class/net/*; do
    i=${d##*/}
    [[ $i != lo && -d $d ]] || continue
    ips=() gateway=()
    while read -r _ _ _ a _; do [[ -n $a ]] && ips+=("${a%/*}"); done < <(limited ip -o -4 addr show dev "$i" 2>/dev/null)
    # The routes to 0.0.0.0; the address is written backwards, in hex.
    while read -r l a g _; do
      [[ $l == "$i" && $a == 00000000 && $g =~ ^[0-9A-F]{8}$ && $g != 00000000 ]] || continue
      gateway+=("$((16#${g:6:2})).$((16#${g:4:2})).$((16#${g:2:2})).$((16#${g:0:2}))")
    done </proc/net/route
    [[ ${#ips[@]} -gt 0 || ${#gateway[@]} -gt 0 ]] || continue
    a=
    [[ -e $d/device/driver ]] && a=$(readlink "$d/device/driver")
    printf %s "$sep"; sep=,
    printf '{"description":'; q "$i${a:+ (${a##*/})}"
    printf ',"mac":'; qn "$(line "$d/address")"
    printf ',"ipv4":'; list "${ips[@]}"
    printf ',"gateway":'; list "${gateway[@]}"
    printf ',"dns":'; if [[ ${#gateway[@]} -gt 0 ]]; then list "${dns[@]}"; else printf '[]'; fi
    printf '}'
  done
  printf ']'
}

audio() {
  local l sep=
  printf '{"devices":['
  if [[ -r /proc/asound/cards ]]; then
    while IFS= read -r l; do
      # " 0 [PCH            ]: HDA-Intel - HDA Intel PCH"
      [[ $l =~ ^\ *[0-9]+\ \[.*\]:\ .*\ -\ (.*)$ ]] || continue
      printf %s "$sep"; sep=,
      printf '{"name":'; q "${BASH_REMATCH[1]}"
      printf ',"status":"OK"}'
    done </proc/asound/cards
  fi
  printf ']}'
}

# The services that have failed.
problems() {
  local out unit load active sub text sep=
  printf '['
  if [[ -d /run/systemd/system ]]; then
    out=$(limited systemctl list-units --failed --plain --no-legend --no-pager 2>/dev/null) || return 1
    while read -r unit load active sub text; do
      [[ -n $unit ]] || continue
      printf %s "$sep"; sep=,
      printf '{"name":'; q "$unit"
      printf ',"class":"unit","status":'; q "$sub"
      printf ',"description":'; q "$text"
      printf '}'
    done < <(printf '%s\n' "$out")
  fi
  printf ']'
}

battery() {
  local d status
  for d in /sys/class/power_supply/*; do
    # Not that of a mouse.
    [[ $(line "$d/type") == Battery && $(line "$d/scope") != Device ]] || continue
    status=$(line "$d/status")
    status=${status,,}
    printf '{"charge_percent":'; n "$(line "$d/capacity")"
    printf ',"status":'; qn "${status// /_}"
    printf '}'
    return
  done
  printf null
}

pending_reboot() {
  local modules=(/lib/modules/*)
  # Some say so; with others the running kernel's files are gone.
  if [[ -e /run/reboot-required || (${#modules[@]} -gt 0 && ! -e /lib/modules/$(uname -r)) ]]; then
    printf true
  else
    printf false
  fi
}

errors=()
# Runs the section $2 and prints it as $1, or $3 if it fails.
section() {
  local out
  if ! out=$("$2" 2>/dev/null) || [[ -z $out ]]; then
    errors+=("$1: no answer")
    out=$3
  fi
  q "$1"
  printf ':%s,' "$out"
}

printf '{'
section os os null
section computer computer null
section cpu cpu null
section memory memory null
section disks disks '[]'
section gpus gpus '[]'
section network network '[]'
section audio audio null
section problem_devices problems '[]'
section battery battery null
section pending_reboot pending_reboot null
printf '"errors":'; list "${errors[@]}"
printf '}\n'
