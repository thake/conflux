# Local Skype for Business Server 2019 Evaluation KVM Lab

Self-contained KVM/Libvirt provisioning kit to run a **local Skype for Business Server 2019 Standard Edition Evaluation** lab (`sfb.lab`) on Linux so Conflux can be verified end-to-end **past the lobby** against a real SfB 2019 server.

> **Why a KVM VM instead of Docker?**
> Skype for Business Server 2019 only runs on Windows Server (requiring Active Directory Domain Services, Enterprise AD CS, DNS SRV records, IIS, and SQL Server Express). It cannot run in Linux containers.

## What This Lab Unlocks (Post-Lobby Real-Server Verification)

Public/third-party SfB servers keep anonymous guests in a waiting lobby, which prevents testing post-admission behavior without an organizer admitting the participant. This local lab creates an **open-lobby (`AccessLevel = Everyone`, anonymous join allowed, lobby bypass enabled)** test meeting on `https://meet.sfb.lab/...` so you can verify against a **real** SfB 2019 server:

- Full UCWA post-`201` lifecycle (`/events` long-polling with `low=5&medium=5&timeout=900`, chat send/receive, typing indicators, roster updates)
- Real SOAP 1.1 WS-Trust Compressed Web Ticket (`/ucwa/v1/applications`) post-`201` headers when OAuth is disabled
- Real AVMCU audio/video SDP negotiation, ICE-UDP / ICE-TCP (`libnice`), SRTP/SRTCP, and TURN/STUN allocation
- Real RDP Application Sharing (`X-DATA` / VBSS / `applicationsharing`)
- Real organizer moderation actions (admit/deny lobby, mute/unmute, promote/demote, eject)
- Blind wire-tap comparison between the official Microsoft SfB client and Conflux (`scripts/run_closed_protocol_wiretap.mjs`)

## Host Requirements

| Resource | Minimum (Lab) | Recommended | Notes |
|---|---|---|---|
| **Free Disk Space** | **65 GiB** | 80+ GiB | ~6.5 GiB ISOs + 60 GiB sparse qcow2 disk + headroom. Supports external/secondary storage via `VM_DIR=/mnt/...`. |
| **RAM** | **12 GiB** VM | **16+ GiB** VM | Single-box DC + AD CS + SQL Express + SfB 2019 FE (lab-only topology; Microsoft recommends 32 GiB for production). |
| **CPU** | 4 vCPUs | 4–8 vCPUs | Hardware virtualization (`/dev/kvm`) required. |
| **Host Packages** | `qemu-system-x86_64`, `libvirt` (`virsh`), `virt-install`, `xorriso` (or `genisoimage`/`mkisofs`) | + `virt-viewer` or `virt-manager` | Preinstalled on most Ubuntu/Fedora KVM setups. |

## Required Official ISOs (Manual Download)

Microsoft Evaluation Center ISOs require interactive registration and cannot be redistributed in this repository. Download the official ISOs and place them into your `ISO_DIR` (defaults to `$VM_DIR/isos`):

1. **`WinServer2019Eval.iso`** — *Windows Server 2019 Standard Evaluation (64-bit ISO, Desktop Experience)*
   - Microsoft Evaluation Center: `https://www.microsoft.com/en-us/evalcenter/evaluate-windows-server-2019`
2. **`SfBServer2019Eval.iso`** — *Skype for Business Server 2019 Evaluation ISO*
   - Microsoft Evaluation Center: `https://www.microsoft.com/en-us/evalcenter/evaluate-skype-for-business-server-2019`
3. **`virtio-win.iso`** — *Fedora VirtIO Windows Drivers*
   - Stable direct download: `https://fedorapeople.org/groups/virt/virtio-win/direct-downloads/stable-virtio/virtio-win.iso`

## Step-by-Step Setup

### 1. Run Host Preflight Check (Read-Only)

Point `VM_DIR` to a filesystem with at least **65 GiB** free (for example, an external SSD if `/` is nearly full):

```bash
VM_DIR=/mnt/external/conflux-sfb2019-lab \
  ./docker/sfb2019-lab/create-lab-vm.sh --check
```

### 2. Create and Boot the KVM VM

Once the three ISOs are placed in `$VM_DIR/isos/`:

```bash
VM_DIR=/mnt/external/conflux-sfb2019-lab \
RAM_MB=16384 \
VCPUS=4 \
  ./docker/sfb2019-lab/create-lab-vm.sh
```

This creates a 60 GiB sparse qcow2 disk, packs `provision/*.ps1` into a local `seed.iso`, attaches all ISOs, and boots the VM on the libvirt `default` NAT network (`192.168.122.0/24`).

Connect to the VM console via `virt-viewer sfb2019-lab` (or `virt-manager`):
1. Install **Windows Server 2019 Standard Evaluation (Desktop Experience)**.
   - On the disk selection screen, click **Load driver** and select the VirtIO SCSI/Storage driver from the `virtio-win` CD (`amd64\2k19\vioscsi.inf` or `viostor.inf`), and install the VirtIO network driver (`NetKVM\2k19\amd64`) once booted.
2. Log in as local `Administrator`.

### 3. Provision AD DS, DNS, CA, and SfB 2019 Inside the VM

Open an elevated **PowerShell** window inside the VM and locate the `CONFLUX_SFB_LAB` CD-ROM drive (typically `F:` or `G:`):

```powershell
Set-ExecutionPolicy -Scope Process -ExecutionPolicy Bypass

# Stage 1: Static IP (192.168.122.50), hostname sfb01, AD DS (sfb.lab), DNS, Enterprise Root CA
# (Reboots automatically after AD DS promotion; re-run with -Phase PostReboot after login)
F:\provision\01-ad-dns-ca.ps1 -Phase PreReboot
# After reboot and login as SFB\Administrator:
F:\provision\01-ad-dns-ca.ps1 -Phase PostReboot

# Stage 2: Windows prerequisites, AD schema/forest/domain prep, single-box SfB 2019 Standard Edition,
#          SAN TLS certificate, Root CA PEM export (C:\SfBShare\sfb-lab-ca.crt)
# (Pass the drive letter of the mounted SfBServer2019Eval.iso, e.g. E:)
F:\provision\02-sfb-install.ps1 -SfBIsoDrive E:

# Stage 3: Enable organizer@sfb.lab, configure open-lobby anonymous join policy, create test meeting
F:\provision\03-create-open-meeting.ps1
```

### 4. Trust the Lab CA and Map Hostnames on Linux

Copy `C:\SfBShare\sfb-lab-ca.crt` (PEM) and `C:\SfBShare\meet-url.txt` from the VM (e.g., via SCP/SMB or copy-paste) to `$VM_DIR/sfb-lab-ca.crt`, then add `/etc/hosts` entries on the Linux host:

```text
192.168.122.50 sfb01.sfb.lab meet.sfb.lab dialin.sfb.lab webext.sfb.lab lyncdiscover.sfb.lab lyncdiscoverinternal.sfb.lab
```

### 5. Run Conflux Live Against the Local SfB 2019 Server

```bash
export SSL_CERT_FILE="$VM_DIR/sfb-lab-ca.crt"
export CONFLUX_WIRETAP_SFB_URL="$(cat "$VM_DIR/meet-url.txt")"

# Run the real-server SfB client integration test (join -> lobby bypass -> chat -> typing -> AVMCU SDP -> leave)
cargo test -p conflux-core --test wiretap_audit wiretap_conflux_sfb_client -- --ignored --nocapture

# Or launch the Conflux GTK4 desktop client directly against the local lab
cargo run -p conflux-ui -- --url "$CONFLUX_WIRETAP_SFB_URL"
```

## Notes & Limitations

- Single-box DC + AD CS + SfB 2019 Standard Edition is **strictly for local evaluation/testing** (not a Microsoft-supported production topology).
- The Evaluation license runs for 180 days; snapshot the VM via `virsh snapshot-create-as sfb2019-lab clean-provisioned` right after Stage 3 so you can revert instantaneously between test runs.
- Keep `sfb.lab` isolated on the local libvirt NAT network (`192.168.122.0/24`); never expose lab credentials or evaluation VMs to public networks.
