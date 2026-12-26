<#
.SYNOPSIS
  Start the test server and control the QEMU VM through it (PowerShell 7.3 or later).
.EXAMPLE
  .\tests\box.ps1 server                      # Start the server, Ctrl+C stops it
  .\tests\box.ps1 connect                     # Connect the running VM to the server, once
  .\tests\box.ps1 status
  .\tests\box.ps1 display_off                 # also: display_on mute unmute reload restart_browser reboot logs update_now ping
  .\tests\box.ps1 set_volume 30               # also: volume_up 10, volume_down 10, identify 30, set_pin '0815'
  .\tests\box.ps1 screenshot picture.jpg
  .\tests\box.ps1 config @{ rotation = 90 }   # also: player_url resolution display_power schedule volume muted osk ...
#>
param(
    [Parameter(Mandatory)]
    [ValidateSet('server', 'connect', 'status', 'config', 'reload', 'restart_browser', 'reboot', 'display_on', 'display_off', 'set_volume', 'volume_up',
        'volume_down', 'mute', 'unmute', 'identify', 'screenshot', 'set_pin', 'logs', 'update_now', 'ping')]
    [string]$Action,
    # Settings for config, otherwise the value of the command or the file for the screenshot
    $Value,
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
    if ($Value -isnot [hashtable]) { throw 'Settings are missing, for example: .\tests\box.ps1 config @{ rotation = 90 }' }
    return (Invoke-RestMethod "$api/$Device/config" -Method Put -Body ($Value | ConvertTo-Json -Depth 4) @request).config
}

$body = @{ action = $Action }
switch ($Action) {
    'set_volume' { $body.value = [int]$Value }
    { $_ -in 'volume_up', 'volume_down' -and $Value } { $body.step = [int]$Value }
    'identify' { if ($Value) { $body.seconds = [int]$Value } }
    # Without quotes PowerShell reads 0815 as the number 815.
    'set_pin' { if ($Value -isnot [string]) { throw "Put the PIN in quotes: .\tests\box.ps1 set_pin '0815'" }; $body.pin = $Value }
}
$id = (Invoke-RestMethod "$api/$Device/cmd" -Method Post -Body ($body | ConvertTo-Json) @request).id
foreach ($try in 1..40) {
    Start-Sleep -Milliseconds 500
    $ack = Invoke-RestMethod "$api/$Device/acks/$id" -SkipHttpErrorCheck -StatusCodeVariable code @request
    if ($code -eq 200) {
        if (-not $ack.ok) { throw "${Action}: $($ack.detail)" }
        if ($Action -eq 'screenshot') {
            Invoke-WebRequest "$api/$Device/screenshot" @request -OutFile ($Value ?? 'screenshot.jpg')
        }
        return $ack.detail
    }
}
throw "$Device did not answer $Action."
