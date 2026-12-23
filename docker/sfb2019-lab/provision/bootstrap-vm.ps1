<#
.SYNOPSIS
    First-logon bootstrap executed automatically by autounattend.xml.
    Installs VirtIO drivers (NetKVM, vioserial) and QEMU Guest Agent so the Linux host
    can orchestrate AD DS, DNS, CA, and SfB Server provisioning headlessly via virsh.
#>
$ErrorActionPreference = "Continue"
Start-Transcript -Path "C:\conflux-bootstrap.log" -Force

try {
    $seedVol = Get-Volume | Where-Object { $_.FileSystemLabel -eq "CONFLUX_SFB_LAB" } | Select-Object -First 1
    if ($seedVol -and $seedVol.DriveLetter) {
        $seedRoot = "$($seedVol.DriveLetter):\"
        Write-Host "Found seed ISO at $seedRoot"

        if (Test-Path "${seedRoot}drivers") {
            Write-Host "Installing VirtIO drivers via pnputil..."
            & pnputil.exe /add-driver "${seedRoot}drivers\*.inf" /subdirs /install
        }

        $qgaMsi = "${seedRoot}qemu-ga-x86_64.msi"
        if (Test-Path $qgaMsi) {
            Write-Host "Installing QEMU Guest Agent ($qgaMsi)..."
            $proc = Start-Process msiexec.exe -ArgumentList "/i `"$qgaMsi`" /qn /norestart" -Wait -PassThru
            Write-Host "qemu-ga MSI exit code: $($proc.ExitCode)"
            Start-Sleep -Seconds 2
            Set-Service -Name "QEMU-GA" -StartupType Automatic -ErrorAction SilentlyContinue
            Start-Service -Name "QEMU-GA" -ErrorAction SilentlyContinue
        }

        # Copy provisioning scripts locally to C:\conflux-lab so they remain accessible across reboots
        $localLab = "C:\conflux-lab"
        New-Item -Path $localLab -ItemType Directory -Force | Out-Null
        if (Test-Path "${seedRoot}provision") {
            Copy-Item -Path "${seedRoot}provision\*" -Destination $localLab -Recurse -Force
        }
    } else {
        Write-Warning "CONFLUX_SFB_LAB volume not found!"
    }

    # Disable Server Manager auto-launch and power sleep/timeout
    New-ItemProperty -Path "HKLM:\SOFTWARE\Microsoft\ServerManager" -Name "DoNotOpenServerManagerAtLogon" -Value 1 -PropertyType DWord -Force | Out-Null
    & powercfg.exe /change monitor-timeout-ac 0
    & powercfg.exe /change standby-timeout-ac 0

    Set-Content -Path "C:\conflux-bootstrap-done.txt" -Value (Get-Date).ToString("o") -Encoding Ascii
    Write-Host "Bootstrap complete."
} finally {
    Stop-Transcript
}
