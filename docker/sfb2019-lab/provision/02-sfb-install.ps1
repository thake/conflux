<#
.SYNOPSIS
    Stage 2: Install Skype for Business Server 2019 Standard Edition prerequisites, AD prep,
             topology, local components, SAN TLS certificate, and export the Lab Root CA PEM.
.DESCRIPTION
    Must be run elevated as SFB\Administrator (Enterprise Admin + Schema Admin) after Stage 1.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [ValidatePattern("^[A-Za-z]:?$")]
    [string]$SfBIsoDrive,

    [string]$DomainName = "sfb.lab",
    [string]$HostName = "sfb01",
    [string]$SharePath = "C:\SfBShare",
    [string]$ShareName = "SfBShare"
)

$ErrorActionPreference = "Stop"
$isoRoot = if ($SfBIsoDrive.EndsWith(":")) { "$SfBIsoDrive\" } else { "${SfBIsoDrive}:\" }
$setupExe = Join-Path $isoRoot "Setup\amd64\Setup.exe"
if (-not (Test-Path $setupExe)) {
    throw "SfB 2019 Setup.exe not found at $setupExe. Pass -SfBIsoDrive with the mounted SfBServer2019Eval.iso drive."
}

$fqdn = "$HostName.$DomainName"
$webExtFqdn = "webext.$DomainName"
Write-Host "=== Stage 2: Installing SfB Server 2019 Standard Edition on $fqdn ===" -ForegroundColor Cyan

# 1. Windows Server 2019 prerequisites (Desktop Experience SKU)
Write-Host "Installing Windows Server roles/features for SfB 2019..."
$features = @(
    "NET-Framework-Core",
    "NET-Framework-45-Core",
    "NET-Framework-45-ASPNET",
    "NET-WCF-HTTP-Activation45",
    "Windows-Identity-Foundation",
    "Web-Server",
    "Web-Static-Content",
    "Web-Default-Doc",
    "Web-Http-Errors",
    "Web-Dir-Browsing",
    "Web-Asp-Net",
    "Web-Asp-Net45",
    "Web-Net-Ext",
    "Web-Net-Ext45",
    "Web-ISAPI-Ext",
    "Web-ISAPI-Filter",
    "Web-Http-Logging",
    "Web-Log-Libraries",
    "Web-Request-Monitor",
    "Web-Http-Tracing",
    "Web-Basic-Auth",
    "Web-Windows-Auth",
    "Web-Client-Auth",
    "Web-Filtering",
    "Web-Stat-Compression",
    "Web-Dyn-Compression",
    "Web-WebSockets",
    "Web-Mgmt-Tools",
    "Web-Mgmt-Console",
    "Web-Mgmt-Service",
    "Web-Scripting-Tools",
    "Web-Mgmt-Compat",
    "Web-Metabase",
    "Web-WMI",
    "Web-Lgcy-Scripting",
    "Web-Lgcy-Mgmt-Console",
    "ManagementOdata",
    "Server-Media-Foundation",
    "BITS"
)
Install-WindowsFeature -Name $features -IncludeManagementTools

# 2. File share for Topology Builder
if (-not (Test-Path $SharePath)) {
    New-Item -Path $SharePath -ItemType Directory -Force | Out-Null
}
if (-not (Get-SmbShare -Name $ShareName -ErrorAction SilentlyContinue)) {
    New-SmbShare -Name $ShareName -Path $SharePath -FullAccess "Everyone" | Out-Null
}

# 3. Install VC++ Redistributables, IIS URL Rewrite, and SfB Core/AdminTools from ISO
Write-Host "Installing SfB prerequisites (VC++ redists + IIS URL Rewrite) from ISO..."
$amd64Dir = Join-Path $isoRoot "Setup\amd64"
foreach ($vc in @("vcredist_11_x64.exe", "vcredist_12_x64.exe", "vcredist_x64.exe")) {
    $vcPath = Join-Path $amd64Dir $vc
    if (Test-Path $vcPath) {
        Write-Host "  Installing $vc..."
        $proc = Start-Process $vcPath -ArgumentList "/install /quiet /norestart" -Wait -PassThru
        if ($proc.ExitCode -ne 0 -and $proc.ExitCode -ne 3010 -and $proc.ExitCode -ne 1638) {
            throw "Prerequisite install failed for $vc (exit code $($proc.ExitCode))"
        }
    }
}
$rewriteMsi = Join-Path $amd64Dir "rewrite_2.0_rtw_x64.msi"
if (Test-Path $rewriteMsi) {
    Write-Host "  Installing rewrite_2.0_rtw_x64.msi..."
    $proc = Start-Process msiexec.exe -ArgumentList "/i `"$rewriteMsi`" /qn /norestart" -Wait -PassThru
    if ($proc.ExitCode -ne 0 -and $proc.ExitCode -ne 3010 -and $proc.ExitCode -ne 1638) {
        throw "MSI install failed for $rewriteMsi (exit code $($proc.ExitCode))"
    }
}

Write-Host "Running SfB core MSI setup (ocscore + admintools)..."
$coreMsi = Join-Path $amd64Dir "Setup\ocscore.msi"
$adminMsi = Join-Path $amd64Dir "Setup\admintools.msi"
foreach ($msi in @($coreMsi, $adminMsi)) {
    if (Test-Path $msi) {
        $proc = Start-Process msiexec.exe -ArgumentList "/i `"$msi`" /qn /norestart" -Wait -PassThru
        if ($proc.ExitCode -ne 0 -and $proc.ExitCode -ne 3010) {
            throw "MSI install failed for $msi (exit code $($proc.ExitCode))"
        }
    }
}
# Ensure Language=1033 (en-US) is present under HKLM\SOFTWARE\Microsoft\Real-Time Communications (required by RTCSrv.exe Phase1Startup)
New-ItemProperty -Path "HKLM:\SOFTWARE\Microsoft\Real-Time Communications" -Name "Language" -Value 1033 -PropertyType DWord -Force | Out-Null

Import-Module SkypeForBusiness -ErrorAction Stop

# 4. Prepare Active Directory Schema, Forest, and Domain
Write-Host "Preparing AD Schema, Forest, and Domain for SfB 2019..."
Install-CsAdServerSchema -Confirm:$false
Enable-CsAdForest -Confirm:$false
Enable-CsAdDomain -Domain $DomainName -Confirm:$false

# Add Administrator to CSAdministrator & RTCUniversalServerAdmins
Add-ADGroupMember -Identity "CSAdministrator" -Members "Administrator" -ErrorAction SilentlyContinue
Add-ADGroupMember -Identity "RTCUniversalServerAdmins" -Members "Administrator" -ErrorAction SilentlyContinue

# 5. Prepare First Standard Edition Server (installs SQL Express RTC/RTCLOCAL/LYNCLOCAL)
Write-Host "Preparing First Standard Edition Server (SQL Express Local Store)..."
Install-CsDatabase -CentralManagementDatabase -SqlServerFqdn $fqdn -SqlInstanceName rtc -Verbose

# 6. Export Enterprise Root CA certificate as PEM for Linux host trust
Write-Host "Exporting Lab Enterprise Root CA PEM to $SharePath\sfb-lab-ca.crt..."
$rootCert = Get-ChildItem Cert:\LocalMachine\Root |
    Where-Object { $_.Subject -like "*Conflux-SfB-Lab-Root-CA*" } |
    Select-Object -First 1
if ($rootCert) {
    $b64 = [System.Convert]::ToBase64String($rootCert.RawData, "InsertLineBreaks")
    $pem = "-----BEGIN CERTIFICATE-----`n$b64`n-----END CERTIFICATE-----`n"
    Set-Content -Path (Join-Path $SharePath "sfb-lab-ca.crt") -Value $pem -Encoding Ascii
} else {
    Write-Warning "Could not locate Conflux-SfB-Lab-Root-CA in Cert:\LocalMachine\Root; export manually via certlm.msc."
}

Write-Host ""
Write-Host "=== Interactive Step: Publish Single-Box Standard Edition Topology ===" -ForegroundColor Yellow
Write-Host "Launch 'Skype for Business Server Topology Builder' from the Start Menu and create a New Topology:"
Write-Host "  - Primary SIP domain     : $DomainName"
Write-Host "  - Front End Pool (Std)   : $fqdn"
Write-Host "  - Features               : Conferencing (Audio/Video + AppSharing + Web), Mediation Server"
Write-Host "  - File Store             : \\$fqdn\$ShareName"
Write-Host "  - External Web Base URL  : https://$webExtFqdn"
Write-Host "  - Simple URLs            : Meet = https://meet.$DomainName , Dialin = https://dialin.$DomainName"
Write-Host "  - Action -> Topology -> Publish Topology"
Write-Host ""
Write-Host "Then run 'Skype for Business Server Deployment Wizard' -> 'Install or Update Skype for Business Server System':"
Write-Host "  - Step 1: Install Local Configuration Store (from CMS)"
Write-Host "  - Step 2: Setup or Remove SfB Server Components"
Write-Host "  - Step 3: Request, Install or Assign Certificates (include SANs: $fqdn, meet.$DomainName, dialin.$DomainName, $webExtFqdn, lyncdiscover.$DomainName, lyncdiscoverinternal.$DomainName)"
Write-Host "  - Step 4: Start Services (Start-CsPool -PoolFqdn $fqdn)"
Write-Host ""
Write-Host "Once Start-CsPool succeeds, proceed to Stage 3: .\03-create-open-meeting.ps1" -ForegroundColor Green
