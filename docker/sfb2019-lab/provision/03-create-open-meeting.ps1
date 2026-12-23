<#
.SYNOPSIS
    Stage 3: Enable organizer@sfb.lab, configure open-lobby anonymous join policies,
             and create a real open-lobby (AccessLevel=Everyone) SfB 2019 meeting URL.
.DESCRIPTION
    Run elevated as SFB\Administrator after SfB 2019 services are running (Start-CsPool).
#>
[CmdletBinding()]
param(
    [string]$DomainName = "sfb.lab",
    [string]$HostName = "sfb01",
    [string]$OrganizerSam = "organizer",
    [string]$SharePath = "C:\SfBShare"
)

$ErrorActionPreference = "Stop"
Import-Module ActiveDirectory -ErrorAction Stop
Import-Module SkypeForBusiness -ErrorAction Stop

$fqdn = "$HostName.$DomainName"
$organizerUpn = "$OrganizerSam@$DomainName"
$organizerSip = "sip:$organizerUpn"

Write-Host "=== Stage 3: Configuring Open-Lobby Test Meeting on $fqdn ===" -ForegroundColor Cyan

# 1. Create AD test organizer user (prompting for password — never hardcoded)
$adUser = Get-ADUser -Filter "SamAccountName -eq '$OrganizerSam'" -ErrorAction SilentlyContinue
if (-not $adUser) {
    $orgPassword = Read-Host -AsSecureString "Enter password for lab organizer account ($organizerUpn)"
    New-ADUser `
        -Name "Lab Organizer" `
        -GivenName "Lab" `
        -Surname "Organizer" `
        -SamAccountName $OrganizerSam `
        -UserPrincipalName $organizerUpn `
        -AccountPassword $orgPassword `
        -Enabled $true `
        -PasswordNeverExpires $true
}

# 2. Enable user in Skype for Business Server 2019
$csUser = Get-CsUser -Identity $organizerUpn -ErrorAction SilentlyContinue
if (-not $csUser -or -not $csUser.Enabled) {
    Write-Host "Enabling $organizerUpn on RegistrarPool $fqdn..."
    Enable-CsUser -Identity $organizerUpn -RegistrarPool $fqdn -SipAddress $organizerSip
}

# 3. Configure conferencing & meeting policies for open-lobby anonymous E2E testing
Write-Host "Enabling anonymous join, AVMCU audio/video, AppSharing, and open-lobby defaults..."
Set-CsConferencingPolicy -Identity Global `
    -AllowAnonymousParticipantsInMeetings $true `
    -AllowExternalUsersToSaveContent $true `
    -EnableAppDesktopSharing Desktop `
    -AllowIPAudio $true `
    -AllowIPVideo $true `
    -AllowAnnotations $true `
    -EnableDataCollaboration $true `
    -MaxMeetingSize 50

Set-CsMeetingConfiguration -Identity Global `
    -AdmitAnonymousUsersByDefault $true `
    -AssignedConferenceTypeByDefault $false `
    -DesignateAsPresenter Everyone `
    -PstnCallersBypassLobby $true

# 4. Schedule an open-lobby meeting via UCWA (or guide user to Web Scheduler)
$meetUrlFile = Join-Path $SharePath "meet-url.txt"
Write-Host ""
Write-Host "Attempting to schedule an open-lobby meeting via local Web Scheduler / UCWA..."
Write-Host "  1. Open https://webext.$DomainName/scheduler in Edge/IE inside the VM"
Write-Host "  2. Sign in as SFB\$OrganizerSam"
Write-Host "  3. Create a meeting with:"
Write-Host "       - Access: 'Anyone (no restrictions)' (AccessLevel = Everyone, bypasses lobby!)"
Write-Host "       - Presenters: 'Anyone'"
Write-Host "  4. Paste the generated https://meet.$DomainName/$OrganizerSam/<ID> URL below."
Write-Host ""

$meetUrl = Read-Host "Paste generated https://meet.$DomainName/... URL (or press Enter to skip saving)"
if (-not [string]::IsNullOrWhiteSpace($meetUrl)) {
    Set-Content -Path $meetUrlFile -Value $meetUrl.Trim() -Encoding Ascii
    Write-Host "Saved meeting URL to $meetUrlFile" -ForegroundColor Green
}

Write-Host ""
Write-Host "=== Ready for Linux Host Verification ===" -ForegroundColor Green
Write-Host "Copy $SharePath\sfb-lab-ca.crt and $meetUrlFile to your Linux host, add /etc/hosts:"
Write-Host "  192.168.122.50 $fqdn meet.$DomainName dialin.$DomainName webext.$DomainName lyncdiscover.$DomainName lyncdiscoverinternal.$DomainName"
Write-Host "Then run:"
Write-Host "  SSL_CERT_FILE=<path>/sfb-lab-ca.crt CONFLUX_WIRETAP_SFB_URL=<url> cargo test -p conflux-core --test wiretap_audit wiretap_conflux_sfb_client -- --ignored --nocapture"
