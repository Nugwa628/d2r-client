#!/bin/sh
# Extract --machine-guid and --volume-serial from a Wine prefix on the host
# without launching Wine. Matches Wine's mountmgr volume serial derivation.

set -eu

usage() {
    cat <<'EOF'
Usage: ids.sh [OPTIONS] [WINEPREFIX]

Print --machine-guid and --volume-serial for a Wine prefix so they can be
passed to d2r-client on Linux or macOS without launching Wine.

Arguments:
  WINEPREFIX              Path to the Wine prefix (default: $WINEPREFIX)

Options:
  -d, --drive LETTER      Windows drive letter to query (default: C)
      --with-cookie       Also locate cookie.bin and include --cookie-path
  -h, --help              Show this help message
EOF
}

die() {
    printf 'ids.sh: %s\n' "$*" >&2
    exit 1
}

drive="C"
with_cookie=0
prefix=""

while [ "$#" -gt 0 ]; do
    case "$1" in
        -h|--help)
            usage
            exit 0
            ;;
        -d|--drive)
            [ "$#" -ge 2 ] || die "option $1 requires a drive letter"
            drive="$2"
            shift 2
            ;;
        --drive=*)
            drive="${1#--drive=}"
            shift
            ;;
        --with-cookie)
            with_cookie=1
            shift
            ;;
        --)
            shift
            break
            ;;
        -*)
            die "unknown option: $1 (try --help)"
            ;;
        *)
            [ -z "$prefix" ] || die "unexpected extra argument: $1"
            prefix="$1"
            shift
            ;;
    esac
done

if [ "$#" -gt 0 ]; then
    [ -z "$prefix" ] || die "unexpected extra argument: $1"
    prefix="$1"
    shift
    [ "$#" -eq 0 ] || die "unexpected extra argument: $1"
fi

if [ -z "$prefix" ]; then
    prefix="${WINEPREFIX:-}"
fi

if [ -z "$prefix" ]; then
    usage >&2
    die "no Wine prefix given (pass a path or set WINEPREFIX)"
fi

[ -d "$prefix" ] || die "Wine prefix directory not found: $prefix"

# Normalize drive argument (accept e.g. C, c, C:, C:\).
drive="${drive%%[:\\/]*}"
case "$drive" in
    [A-Za-z]) ;;
    *) die "invalid drive letter: $drive (expected A-Z)" ;;
esac

drive_upper=$(printf '%s' "$drive" | tr '[:lower:]' '[:upper:]')
drive_lower=$(printf '%s' "$drive" | tr '[:upper:]' '[:lower:]')

system_reg="$prefix/system.reg"
if [ ! -f "$system_reg" ] || [ ! -r "$system_reg" ]; then
    die "system.reg not found or unreadable: $system_reg"
fi

guid=$(awk '
    BEGIN { in_sec = 0; guid = "" }
    {
        sub(/\r$/, "")
        low = tolower($0)
        if (substr($0, 1, 1) == "[") {
            in_sec = (index(low, "[software\\\\microsoft\\\\cryptography]") == 1)
            next
        }
        if (in_sec && low ~ /^"machineguid"="[^"]+"[[:space:]]*$/) {
            val = $0
            sub(/^"[^"]+"="/, "", val)
            sub(/"[[:space:]]*$/, "", val)
            guid = val
            exit
        }
    }
    END { if (guid != "") print guid }
' "$system_reg")

[ -n "$guid" ] || die "MachineGuid not found in $system_reg"

if ! printf '%s\n' "$guid" | grep -Eq '^[0-9A-Fa-f]{8}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{12}$'; then
    die "invalid MachineGuid format in $system_reg"
fi

# Resolve the target Windows drive root directory.
drive_root=""
if [ -d "$prefix/dosdevices/${drive_lower}:" ]; then
    drive_root=$(cd "$prefix/dosdevices/${drive_lower}:" 2>/dev/null && pwd -P) || drive_root=""
elif [ "$drive_upper" = "C" ] && [ -d "$prefix/drive_c" ]; then
    drive_root=$(cd "$prefix/drive_c" 2>/dev/null && pwd -P) || drive_root=""
fi

[ -n "$drive_root" ] || die "drive ${drive_upper}: not found in Wine prefix: $prefix"

# Derive the volume serial the same way Wine's mountmgr.sys does:
# 1. Read <drive_root>/.windows-serial as hex (strtoul base 16, low 32 bits).
# 2. If absent or 0 and <drive_root> is a mount point with a 128-bit UUID,
#    take the last 4 bytes of the UUID as a little-endian DWORD.
# 3. Otherwise fall back to Wine's get_default_uuid(letter): ('A' + letter) << 24
#    (e.g. 43000000 for C:).
serial=""

serial_file="$drive_root/.windows-serial"
if [ -f "$serial_file" ] && [ -r "$serial_file" ]; then
    raw_serial=$(dd if="$serial_file" bs=32 count=1 2>/dev/null | tr -d '\000' || true)
    serial=$(printf '%s\n' "$raw_serial" | awk '
        {
            sub(/\r$/, "")
            sub(/^[[:space:]]+/, "")
            sub(/^0[xX]/, "")
            if (match($0, /^[0-9A-Fa-f]+/)) {
                h = toupper(substr($0, RSTART, RLENGTH))
                if (length(h) > 8) h = substr(h, length(h) - 7)
                while (length(h) < 8) h = "0" h
                if (h != "00000000") print h
            }
            exit
        }
    ')
fi

if [ -z "$serial" ] && command -v findmnt >/dev/null 2>&1; then
    fs_uuid=$(findmnt -rn -o UUID --mountpoint "$drive_root" 2>/dev/null || true)
    if [ -n "$fs_uuid" ]; then
        serial=$(printf '%s\n' "$fs_uuid" | awk '
            {
                gsub(/-/, "")
                if ($0 ~ /^[0-9A-Fa-f]{32}$/) {
                    t = toupper(substr($0, 25, 8))
                    le = substr(t, 7, 2) substr(t, 5, 2) substr(t, 3, 2) substr(t, 1, 2)
                    if (le != "00000000") print le
                }
            }
        ')
    fi
fi

if [ -z "$serial" ]; then
    serial=$(printf '%02X000000' "'$drive_upper")
fi

if [ "$with_cookie" -eq 1 ]; then
    cookie_path=""
    c_root=""
    if [ -d "$prefix/dosdevices/c:" ]; then
        c_root=$(cd "$prefix/dosdevices/c:" 2>/dev/null && pwd -P) || c_root=""
    elif [ -d "$prefix/drive_c" ]; then
        c_root=$(cd "$prefix/drive_c" 2>/dev/null && pwd -P) || c_root=""
    fi
    if [ -n "$c_root" ] && [ -d "$c_root/users" ]; then
        for user_dir in "$c_root/users"/*; do
            [ -d "$user_dir" ] || continue
            cand="$user_dir/AppData/Local/Blizzard Entertainment/ClientSdk/cookie.bin"
            if [ -f "$cand" ] && [ -s "$cand" ]; then
                cookie_path="$cand"
                case "${user_dir##*/}" in
                    Public|Default|"Default User"|"All Users") ;;
                    *) break ;;
                esac
            fi
        done
    fi
    [ -n "$cookie_path" ] || die "cookie.bin not found under $prefix/drive_c/users/*/AppData/Local/Blizzard Entertainment/ClientSdk/"
    # Quote cookie path safely for shell copy-paste (it contains spaces).
    escaped_cookie=$(printf '%s' "$cookie_path" | sed "s/'/'\\\\''/g")
    printf -- "--cookie-path '%s' --machine-guid %s --volume-serial %s\n" "$escaped_cookie" "$guid" "$serial"
else
    printf -- '--machine-guid %s --volume-serial %s\n' "$guid" "$serial"
fi
