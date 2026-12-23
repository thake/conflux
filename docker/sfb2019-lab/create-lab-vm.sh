#!/usr/bin/env bash
set -euo pipefail

# Provision or preflight-check a local Skype for Business Server 2019 Evaluation KVM VM.
# Usage:
#   VM_DIR=/path/to/storage ./docker/sfb2019-lab/create-lab-vm.sh --check
#   VM_DIR=/path/to/storage ./docker/sfb2019-lab/create-lab-vm.sh

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

CHECK_ONLY=0
for arg in "$@"; do
  case "$arg" in
    --check|-n) CHECK_ONLY=1 ;;
    -h|--help)
      sed -n '3,7p' "$0" | sed 's/^# \{0,1\}//'
      exit 0
      ;;
    *)
      echo "Unknown option: $arg (use --check or --help)" >&2
      exit 2
      ;;
  esac
done

VM_NAME="${VM_NAME:-sfb2019-lab}"
VM_DIR="${VM_DIR:-${XDG_DATA_HOME:-$HOME/.local/share}/conflux-sfb2019-lab}"
ISO_DIR="${ISO_DIR:-$VM_DIR/isos}"
DISK_GB="${DISK_GB:-60}"
MIN_FREE_GB="${MIN_FREE_GB:-$((DISK_GB + 5))}"
RAM_MB="${RAM_MB:-16384}"
VCPUS="${VCPUS:-4}"
NETWORK="${NETWORK:-default}"

WIN_ISO="${WIN_ISO:-$ISO_DIR/WinServer2019Eval.iso}"
SFB_ISO="${SFB_ISO:-$ISO_DIR/SfBServer2019Eval.iso}"
VIRTIO_ISO="${VIRTIO_ISO:-$ISO_DIR/virtio-win.iso}"

FAILURES=0
WARNINGS=0

ok()   { printf "  [OK]   %s\n" "$1"; }
warn() { printf "  [WARN] %s\n" "$1"; WARNINGS=$((WARNINGS + 1)); }
fail() { printf "  [FAIL] %s\n" "$1"; FAILURES=$((FAILURES + 1)); }

find_existing_ancestor() {
  local p="$1"
  while [[ ! -e "$p" && "$p" != "/" ]]; do
    p="$(dirname "$p")"
  done
  printf "%s\n" "$p"
}

echo "=== Conflux SfB Server 2019 Evaluation KVM Lab Preflight ==="
echo "  VM_NAME : $VM_NAME"
echo "  VM_DIR  : $VM_DIR"
echo "  ISO_DIR : $ISO_DIR"
echo "  VM SPEC : ${VCPUS} vCPUs, ${RAM_MB} MiB RAM, ${DISK_GB} GiB disk (min ${MIN_FREE_GB} GiB free)"
echo

# 1. KVM hardware virtualization
if [[ -r /dev/kvm && -w /dev/kvm ]]; then
  ok "/dev/kvm is accessible for hardware-accelerated virtualization"
elif [[ -e /dev/kvm ]]; then
  fail "/dev/kvm exists but current user lacks rw access (add user to 'kvm' group)"
else
  fail "/dev/kvm not found (enable VT-x/AMD-V in BIOS and load kvm_intel/kvm_amd)"
fi

# 2. Required host tools
for cmd in qemu-system-x86_64 virsh virt-install; do
  if command -v "$cmd" >/dev/null 2>&1; then
    ok "Found tool: $cmd ($(command -v "$cmd"))"
  else
    fail "Missing required tool: $cmd"
  fi
done

ISO_TOOL=""
for cmd in xorriso genisoimage mkisofs; do
  if command -v "$cmd" >/dev/null 2>&1; then
    ISO_TOOL="$cmd"
    ok "Found ISO builder: $cmd"
    break
  fi
done
if [[ -z "$ISO_TOOL" ]]; then
  fail "Missing ISO builder (install one of: xorriso, genisoimage, mkisofs)"
fi

# 3. Free disk space on VM_DIR mountpoint
PROBE_PATH="$(find_existing_ancestor "$VM_DIR")"
AVAIL_KB="$(df -Pk "$PROBE_PATH" | awk 'NR==2 {print $4}')"
AVAIL_GB="$((AVAIL_KB / 1024 / 1024))"
MOUNT_SRC="$(df -Pk "$PROBE_PATH" | awk 'NR==2 {print $6}')"
if (( AVAIL_GB >= MIN_FREE_GB )); then
  ok "Disk space on $MOUNT_SRC ($PROBE_PATH): ${AVAIL_GB} GiB free >= ${MIN_FREE_GB} GiB required"
else
  fail "Insufficient disk space on $MOUNT_SRC: ${AVAIL_GB} GiB free < ${MIN_FREE_GB} GiB required (set VM_DIR=/path/to/larger/drive)"
fi

# 4. Host memory check
TOTAL_MEM_MB="$(awk '/^MemTotal:/ {printf "%d", $2/1024}' /proc/meminfo)"
AVAIL_MEM_MB="$(awk '/^MemAvailable:/ {printf "%d", $2/1024}' /proc/meminfo)"
if (( TOTAL_MEM_MB < RAM_MB )); then
  fail "Host total RAM (${TOTAL_MEM_MB} MiB) is less than requested VM RAM (${RAM_MB} MiB)"
elif (( AVAIL_MEM_MB < RAM_MB )); then
  warn "Host currently available RAM (${AVAIL_MEM_MB} MiB) is below requested VM RAM (${RAM_MB} MiB); close heavy apps or lower RAM_MB=12288 before starting"
else
  ok "Host RAM: ${AVAIL_MEM_MB} MiB available / ${TOTAL_MEM_MB} MiB total (VM requests ${RAM_MB} MiB)"
fi

# 5. Official Evaluation ISOs
check_iso() {
  local label="$1" path="$2" url="$3"
  if [[ -f "$path" && -s "$path" ]]; then
    local size_mb
    size_mb="$(du -m "$path" | awk '{print $1}')"
    ok "$label found ($path, ${size_mb} MiB)"
  else
    fail "$label missing at $path (download from $url)"
  fi
}

check_iso "Windows Server 2019 Evaluation ISO" "$WIN_ISO" \
  "https://www.microsoft.com/en-us/evalcenter/evaluate-windows-server-2019"
check_iso "Skype for Business Server 2019 Evaluation ISO" "$SFB_ISO" \
  "https://www.microsoft.com/en-us/evalcenter/evaluate-skype-for-business-server-2019"
check_iso "VirtIO Windows Drivers ISO" "$VIRTIO_ISO" \
  "https://fedorapeople.org/groups/virt/virtio-win/direct-downloads/stable-virtio/virtio-win.iso"

echo
if (( FAILURES > 0 )); then
  echo "Preflight FAILED with $FAILURES blocking issue(s) and $WARNINGS warning(s)." >&2
  exit 1
fi

echo "Preflight PASSED ($WARNINGS warning(s))."
if (( CHECK_ONLY == 1 )); then
  exit 0
fi

# Refuse to clobber an existing libvirt domain
if virsh dominfo "$VM_NAME" >/dev/null 2>&1; then
  echo "ERROR: libvirt VM '$VM_NAME' already exists. Remove it first or pick another VM_NAME." >&2
  exit 1
fi

mkdir -p "$VM_DIR"
SEED_STAGE="$(mktemp -d)"
trap 'rm -rf "$SEED_STAGE"' EXIT

mkdir -p "$SEED_STAGE/provision"
cp "$SCRIPT_DIR"/provision/*.ps1 "$SEED_STAGE/provision/"
cp "$SCRIPT_DIR/README.md" "$SEED_STAGE/README-LAB.txt"

SEED_ISO="$VM_DIR/conflux-sfb-seed.iso"
echo "Building provisioning seed ISO: $SEED_ISO"
case "$ISO_TOOL" in
  xorriso)
    xorriso -as mkisofs -R -J -V "CONFLUX_SFB_LAB" -o "$SEED_ISO" "$SEED_STAGE"
    ;;
  genisoimage|mkisofs)
    "$ISO_TOOL" -R -J -V "CONFLUX_SFB_LAB" -o "$SEED_ISO" "$SEED_STAGE"
    ;;
esac

DISK_PATH="$VM_DIR/${VM_NAME}.qcow2"
if [[ ! -f "$DISK_PATH" ]]; then
  echo "Creating sparse ${DISK_GB} GiB qcow2 disk: $DISK_PATH"
  qemu-img create -f qcow2 "$DISK_PATH" "${DISK_GB}G"
fi

echo "Launching libvirt VM '$VM_NAME'..."
virt-install \
  --name "$VM_NAME" \
  --memory "$RAM_MB" \
  --vcpus "$VCPUS" \
  --cpu host-passthrough \
  --machine q35 \
  --os-variant win2k19 \
  --disk "path=$DISK_PATH,format=qcow2,bus=virtio,cache=writeback" \
  --disk "path=$WIN_ISO,device=cdrom,bus=sata" \
  --disk "path=$SFB_ISO,device=cdrom,bus=sata" \
  --disk "path=$VIRTIO_ISO,device=cdrom,bus=sata" \
  --disk "path=$SEED_ISO,device=cdrom,bus=sata" \
  --network "network=$NETWORK,model=virtio" \
  --graphics vnc,listen=127.0.0.1 \
  --video qxl \
  --boot cdrom,hd \
  --noautoconsole

echo
echo "VM '$VM_NAME' created and booting."
echo "Connect to console: virt-viewer $VM_NAME"
echo "Inside Windows, run the PowerShell scripts from the CONFLUX_SFB_LAB CD-ROM (provision/01..03)."
