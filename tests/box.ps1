<#
.SYNOPSIS
  Start the test server and control the QEMU VM through it (PowerShell 7.3 or later).
.EXAMPLE
  .\tests\box.ps1 server                      # Start the server, Ctrl+C stops it
  .\tests\box.ps1 connect                     # Connect the running VM to the server, once
  .\tests\box.ps1 status
  .\tests\box.ps1 display_off                 # also: display_on reload reboot logs update_now ping
  .\tests\box.ps1 config @{ rotation = 90 }   # also: player_url mode resolution display_power schedule
#>
param(
    [Parameter(Mandatory)]
    [ValidateSet('server', 'connect', 'status', 'config', 'reload', 'reboot', 'display_on', 'display_off', 'logs', 'update_now', 'ping')]
    [string]$Action,
    [hashtable]$Settings,
    [string]$Device = 'FLK-123456',
    [string]$VmDir = 'E:\Claude\FLK-VM',
    [string]$Distro = 'Debian'
)
$ErrorActionPreference = 'Stop'
$dir = Join-Path $VmDir 'server'

if ($Action -eq 'server') {
    New-Item -ItemType Directory -Force $dir | Out-Null
    $linuxDir = wsl -d $Distro -- wslpath -a $dir.Replace('\', '/')
    $script = wsl -d $Distro -- wslpath -a "$PSScriptRoot/server.sh".Replace('\', '/')
    wsl -d $Distro -- bash $script $linuxDir $Device
    return
}
if (-not (Test-Path "$dir\api-key")) { throw 'The test server has never been started. First run: .\tests\box.ps1 server' }

if ($Action -eq 'connect') {
    $ca = [Convert]::ToBase64String([IO.File]::ReadAllBytes("$dir\mosquitto\config\certs\ca.crt"))
    $token = (Get-Content "$dir\device-token" -Raw).Trim()
    $setup = "set -e; umask 077; echo $ca | base64 -d > /data/certs/ca.crt; echo $token > /data/certs/mqtt-token.txt; " +
        "sed -i 's/^TENANT_ID=.*/TENANT_ID=test/; s/^MQTT_HOST=.*/MQTT_HOST=10.0.2.2/; s/^MQTT_PORT=.*/MQTT_PORT=8883/; s/^MQTT_TLS=.*/MQTT_TLS=true/' /data/config/flk.conf; " +
        'chmod 644 /data/config/flk.conf; systemctl restart flk-agent; sleep 4; journalctl -u flk-agent -n 3 -o cat --no-pager'
    ssh -n -i "$VmDir\ssh-key" -p 2240 -o StrictHostKeyChecking=no -o UserKnownHostsFile=NUL -o LogLevel=ERROR root@127.0.0.1 $setup
    return
}

$api = 'http://localhost:8080/api/v1/tenants/test/devices'
$request = @{ Headers = @{ 'X-API-Key' = (Get-Content "$dir\api-key" -Raw).Trim() }; ContentType = 'application/json' }

if ($Action -eq 'status') {
    $state = (Invoke-RestMethod $api @request).devices.$Device
    if (-not $state) { throw "$Device has not reported yet. Is the VM running and did 'connect' succeed?" }
    return $state
}
if ($Action -eq 'config') {
    if (-not $Settings) { throw 'Settings are missing, for example: .\tests\box.ps1 config @{ rotation = 90 }' }
    return (Invoke-RestMethod "$api/$Device/config" -Method Put -Body ($Settings | ConvertTo-Json -Depth 4) @request).config
}

$id = (Invoke-RestMethod "$api/$Device/cmd" -Method Post -Body (@{ action = $Action } | ConvertTo-Json) @request).id
foreach ($try in 1..40) {
    Start-Sleep -Milliseconds 500
    $ack = Invoke-RestMethod "$api/$Device/acks/$id" -SkipHttpErrorCheck -StatusCodeVariable code @request
    if ($code -eq 200) {
        if (-not $ack.ok) { throw "${Action}: $($ack.detail)" }
        return $ack.detail
    }
}
throw "$Device did not answer $Action."
