<#
.SYNOPSIS
  Test FLK in QEMU on Windows (PowerShell 7.3 or later).
.EXAMPLE
  .\tests\vm.ps1 install             # Install to a new virtual disk
  .\tests\vm.ps1 run                 # Start the installed kiosk
  .\tests\vm.ps1 run -Offline        # No internet, shows the fallback screen
  .\tests\vm.ps1 ssh                 # Root shell in the running VM
#>
param(
    [Parameter(Mandatory)][ValidateSet('install', 'run', 'ssh')][string]$Action,
    [string]$VmDir = 'E:\Claude\FLK-VM',
    [string]$Iso = "$PSScriptRoot\..\flk-debian13-autoinstall.iso",
    [string]$QemuDir = "$env:ProgramFiles\qemu",
    [switch]$Offline
)
$ErrorActionPreference = 'Stop'
if ($PSVersionTable.PSVersion -lt [version]'7.3') { throw 'Please run this with PowerShell 7.3 or later (pwsh).' }

$disk = Join-Path $VmDir 'flk.qcow2'
$key = Join-Path $VmDir 'ssh-key'

if ($Action -eq 'ssh') {
    ssh -i $key -p 2240 -o StrictHostKeyChecking=no -o UserKnownHostsFile=NUL -o LogLevel=ERROR root@127.0.0.1
    return
}

# Cog crashes in drm mode without a GPU, hence virtio-vga-gl.
$vm = @(
    '-accel', 'whpx', '-smp', '4', '-m', '3072', '-machine', 'q35',
    '-vga', 'none', '-device', 'virtio-vga-gl,xres=1920,yres=1080', '-display', 'sdl,gl=on',
    '-nic', "user,model=e1000e,hostfwd=tcp:127.0.0.1:2240-:22$(if ($Offline) { ',restrict=on' })",
    '-drive', "if=none,id=disk,file=$disk", '-device', 'ide-hd,drive=disk,bootindex=1',
    '-device', 'qemu-xhci', '-device', 'usb-tablet'
)

if ($Action -eq 'install') {
    if (Test-Path $disk) { throw "$disk already exists. Delete it first to reinstall." }
    $isoPath = (Resolve-Path $Iso).Path
    New-Item -ItemType Directory -Force $VmDir | Out-Null
    & "$QemuDir\qemu-img.exe" create -q -f qcow2 $disk 32G
    # -no-reboot ends QEMU after the installation, otherwise the stick would boot again.
    $vm += '-no-reboot', '-drive', "if=none,id=stick,format=raw,readonly=on,file=$isoPath",
        '-device', 'usb-storage,drive=stick,removable=on,bootindex=0'
} else {
    if (-not (Test-Path $disk)) { throw "$disk is missing. First run: .\tests\vm.ps1 install" }
    if (-not (Test-Path $key)) { ssh-keygen -q -t ed25519 -N '' -f $key }

    # Cog's default renderer stays black with GPU emulation on Windows. With rotation, FLK uses gles anyway.
    $dropin = @'
[Service]
Environment=FLK_CONF=/run/kiosk/flk.conf
ExecStartPre=/bin/sh -c 'cat /etc/flk/flk.conf > /run/kiosk/flk.conf; . /etc/flk/flk.conf; if [ "$${DISPLAY_ROTATION:-0}" = 0 ]; then echo EXTRA_COG_ARGS=--platform-params=renderer=gles >> /run/kiosk/flk.conf; fi'

'@
    # systemd reads these credentials at boot, the installed system stays unchanged.
    $credentials = @{
        'ssh.authorized_keys.root'              = Get-Content "$key.pub" -Raw
        'systemd.unit-dropin.flk-kiosk.service' = $dropin.Replace("`r", '')
    }
    foreach ($name in $credentials.Keys) {
        $value = [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($credentials[$name]))
        $vm += '-smbios', "type=11,value=io.systemd.credential.binary:$name=$value"
    }
}

& "$QemuDir\qemu-system-x86_64.exe" @vm
