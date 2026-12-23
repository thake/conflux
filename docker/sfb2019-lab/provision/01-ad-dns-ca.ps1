<#
.SYNOPSIS
    Stage 1: Configure static IP, hostname, Active Directory DS (sfb.lab), DNS, and Enterprise Root CA.
.DESCRIPTION
    Lab-only single-box domain controller + CA setup for Skype for Business Server 2019 Evaluation.
    Run elevated:
      1) .\01-ad-dns-ca.ps1 -Phase PreReboot
      2) After reboot (login as SFB\Administrator): .\01-ad-dns-ca.ps1 -Phase PostReboot
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [ValidateSet("PreReboot", "PostReboot")]
    [string]$Phase,

    [string]$DomainName = "sfb.lab",
    [string]$NetbiosName = "SFB",
    [string]$HostName = "sfb01",
    [string]$StaticIp = "192.168.122.50",
    [int]$PrefixLength = 24,
    [string]$Gateway = "192.168.122.1",
    [string]$ForwarderDns = "192.168.122.1"
)

$ErrorActionPreference = "Stop"

if ($Phase -eq "PreReboot") {
    Write-Host "=== Stage 1 (PreReboot): Network, Hostname, and AD DS Forest ===" -ForegroundColor Cyan

    $adapter = Get-NetAdapter | Where-Object { $_.Status -eq "Up" } | Select-Object -First 1
    if (-not $adapter) {
        throw "No active network adapter found. Install the VirtIO NetKVM driver from virtio-win.iso first."
    }

    $existingIp = Get-NetIPAddress -InterfaceIndex $adapter.InterfaceIndex -AddressFamily IPv4 -ErrorAction SilentlyContinue |
        Where-Object { $_.IPAddress -eq $StaticIp }
    if (-not $existingIp) {
        Write-Host "Setting static IP $StaticIp/$PrefixLength (GW $Gateway) on $($adapter.Name)..."
        Get-NetIPAddress -InterfaceIndex $adapter.InterfaceIndex -AddressFamily IPv4 -ErrorAction SilentlyContinue |
            Remove-NetIPAddress -Confirm:$false -ErrorAction SilentlyContinue
        Get-NetRoute -InterfaceIndex $adapter.InterfaceIndex -DestinationPrefix "0.0.0.0/0" -ErrorAction SilentlyContinue |
            Remove-NetRoute -Confirm:$false -ErrorAction SilentlyContinue
        New-NetIPAddress -InterfaceIndex $adapter.InterfaceIndex -IPAddress $StaticIp -PrefixLength $PrefixLength -DefaultGateway $Gateway | Out-Null
    }
    Set-DnsClientServerAddress -InterfaceIndex $adapter.InterfaceIndex -ServerAddresses @("127.0.0.1")

    if ($env:COMPUTERNAME -ne $HostName) {
        Write-Host "Renaming host to $HostName (reboot required before AD promotion)..."
        Rename-Computer -NewName $HostName -Force
        Write-Host "Rebooting now. After restart, re-run: .\01-ad-dns-ca.ps1 -Phase PreReboot" -ForegroundColor Yellow
        Restart-Computer -Force
        return
    }

    Write-Host "Installing AD-Domain-Services and DNS roles (AD CS must be added after DC promotion)..."
    Install-WindowsFeature -Name AD-Domain-Services, DNS, RSAT-AD-Tools, RSAT-DNS-Server -IncludeManagementTools

    $dsrmPassword = Read-Host -AsSecureString "Enter a strong SafeModeAdministrator (DSRM) password for $DomainName"

    Write-Host "Promoting $HostName to AD DS forest root DC for $DomainName (auto-reboots)..."
    Install-ADDSForest `
        -DomainName $DomainName `
        -DomainNetbiosName $NetbiosName `
        -SafeModeAdministratorPassword $dsrmPassword `
        -InstallDns:$true `
        -CreateDnsDelegation:$false `
        -ForestMode WinThreshold `
        -DomainMode WinThreshold `
        -Force:$true
    return
}

# PostReboot phase
Write-Host "=== Stage 1 (PostReboot): Enterprise Root CA & SfB DNS Records ===" -ForegroundColor Cyan

# Ensure DNS forwards external queries to libvirt gateway
Add-DnsServerForwarder -IPAddress $ForwarderDns -ErrorAction SilentlyContinue

# Configure Enterprise Root CA (idempotent check)
$caService = Get-Service -Name CertSvc -ErrorAction SilentlyContinue
if (-not $caService -or $caService.Status -ne "Running") {
    Write-Host "Installing ADCS-Cert-Authority role and configuring Enterprise Root CA..."
    Install-WindowsFeature -Name ADCS-Cert-Authority -IncludeManagementTools | Out-Null
    Install-AdcsCertificationAuthority `
        -CAType EnterpriseRootCA `
        -CACommonName "Conflux-SfB-Lab-Root-CA" `
        -KeyLength 2048 `
        -HashAlgorithmName SHA256 `
        -ValidityPeriod Years `
        -ValidityPeriodUnits 5 `
        -Force
}

# Create SfB 2019 DNS A records and _sipinternaltls SRV record
$aRecords = @(
    "meet",
    "dialin",
    "admin",
    "webext",
    "lyncdiscover",
    "lyncdiscoverinternal"
)
foreach ($rec in $aRecords) {
    $exists = Get-DnsServerResourceRecord -ZoneName $DomainName -Name $rec -RRType A -ErrorAction SilentlyContinue
    if (-not $exists) {
        Write-Host "Adding DNS A record: $rec.$DomainName -> $StaticIp"
        Add-DnsServerResourceRecordA -ZoneName $DomainName -Name $rec -IPv4Address $StaticIp
    }
}

$srvExists = Get-DnsServerResourceRecord -ZoneName $DomainName -Name "_sipinternaltls._tcp" -RRType SRV -ErrorAction SilentlyContinue
if (-not $srvExists) {
    Write-Host "Adding DNS SRV record: _sipinternaltls._tcp.$DomainName -> $HostName.$DomainName:5061"
    Add-DnsServerResourceRecord -Srv `
        -ZoneName $DomainName `
        -Name "_sipinternaltls._tcp" `
        -DomainName "$HostName.$DomainName." `
        -Port 5061 `
        -Priority 0 `
        -Weight 0
}

Write-Host "Stage 1 complete. Proceed to Stage 2: .\02-sfb-install.ps1 -SfBIsoDrive <E:>" -ForegroundColor Green
