# Boots the VM in nix/vm.nix, running the current checkout's debug build of custco.

usage() {
  cat <<USAGE
usage: custco-vm [--headless]
       custco-vm key <keys>

Builds custco, then boots a VM where it's the root compositor of a GDM session, in a window.
Ctrl+Alt+Backspace in the VM restarts custco, picking up whatever was built since.

While the pointer is over the window, the VM gets the whole keyboard, Win+arrows included.
Don't use QEMU's Grab Input (Ctrl+Alt+G): it locks the pointer, and the VM's tablet then
can't see it move.

  --headless  no window; the screen is on VNC at 127.0.0.1:5977 instead
  key         sends keys the host would otherwise keep for itself, such as
              custco-vm key ctrl-alt-f3 (names are QEMU's: meta_l, ret, left, ...)

custco's output goes to target/vm/session.log, and Quickshell's to target/vm/quickshell.log.
Quickshell runs nix/quickshell/shell.qml, and restarts along with custco.
USAGE
  exit 1
}

root=$(git rev-parse --show-toplevel)
state="$root/target/vm"
qmp="$state/qmp.sock"

is_running() {
  [ -S "$qmp" ] && socat -u OPEN:/dev/null "UNIX-CONNECT:$qmp" 2>/dev/null
}

send_keys() {
  local keys
  keys=$(printf '%s' "$1" | tr '-' '\n' | sed 's/.*/{"type":"qcode","data":"&"}/' | paste -sd,)
  local reply
  reply=$(
    {
      echo '{"execute":"qmp_capabilities"}'
      echo "{\"execute\":\"send-key\",\"arguments\":{\"keys\":[$keys]}}"
      sleep 0.3
    } | socat - "UNIX-CONNECT:$qmp"
  )
  if grep -q '"error"' <<<"$reply"; then
    grep -o '"desc": *"[^"]*"' <<<"$reply" >&2
    exit 1
  fi
}

# Grabbing on hover takes the keyboard but leaves the pointer alone, since the VM's mouse is an
# absolute tablet that needs to see where the host pointer is.
display="-display gtk,gl=on,grab-on-hover=on"
case "${1:-}" in
  key)
    [ $# -eq 2 ] || usage
    is_running || { echo "custco-vm isn't running" >&2; exit 1; }
    send_keys "$2"
    exit
    ;;
  --headless)
    render_node=$(find /dev/dri -name 'renderD*' | sort | head -1)
    display="-display egl-headless,rendernode=$render_node -vnc 127.0.0.1:77"
    ;;
  "") ;;
  *) usage ;;
esac

if is_running; then
  echo "custco-vm is already running" >&2
  exit 1
fi

(cd "$root" && cargo build)

mkdir -p "$state"
# The VM's user writes the session log here, and doesn't share the host user's uid. Each boot
# starts a new log.
chmod 777 "$state"
for log in session quickshell; do
  : >"$state/$log.log"
  chmod 666 "$state/$log.log"
done

echo "building the VM..."
runner=$(nix build --no-link --print-out-paths "$root#vm")

export CUSTCO_DIR="$root"
export NIX_DISK_IMAGE="$state/disk.qcow2"
export QEMU_OPTS="$display -qmp unix:$qmp,server=on,wait=off ${QEMU_OPTS:-}"
exec "$runner"/bin/run-custco-vm-vm
