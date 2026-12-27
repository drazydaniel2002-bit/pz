# Pasa Microsoft Defender, con las firmas de hoy, por los archivos que se le digan: analizándolos y como si
# los bajara un navegador. Sale con error si marca alguno. Lo usan cuarentena.yml y antivirus.yml, en las
# máquinas de GitHub: no es para el equipo de nadie, porque cambia los ajustes de Defender.
#   powershell -File launcher/herramientas/defender.ps1 -Archivos uno.exe,otro.zip
param([Parameter(Mandatory)][string]$Archivos)
$ErrorActionPreference = 'Stop'
if (-not $env:GITHUB_ACTIONS) { throw 'Solo en GitHub Actions' }
$mp = "$env:ProgramFiles\Windows Defender\MpCmdRun.exe"
$archivos = $Archivos -split ',' | ForEach-Object { (Resolve-Path $_).Path }

# Estas máquinas vienen con sus discos excluidos y sin mirar las descargas.
$excluidas = (Get-MpPreference).ExclusionPath
Write-Host "excluido hasta ahora: $excluidas"
if ($excluidas) { Remove-MpPreference -ExclusionPath $excluidas }
Set-MpPreference -MAPSReporting Advanced -SubmitSamplesConsent NeverSend -DisableBlockAtFirstSeen $false -DisableIOAVProtection $false
& $mp -SignatureUpdate | Select-Object -Last 3

function Analizar($f) {
    & $mp -Scan -ScanType 3 -File $f -DisableRemediation | Where-Object { $_ } | ForEach-Object { Write-Host "  $_" }
    $LASTEXITCODE -ne 0
}

Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
// Lo que llama un navegador al acabar una descarga.
[ComImport, Guid("73db1241-1e85-4581-8e4f-a81e1d0f8c57"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
public interface IAttachmentExecute {
    [PreserveSig] int SetClientTitle([MarshalAs(UnmanagedType.LPWStr)] string t);
    [PreserveSig] int SetClientGuid(ref Guid g);
    [PreserveSig] int SetLocalPath([MarshalAs(UnmanagedType.LPWStr)] string p);
    [PreserveSig] int SetFileName([MarshalAs(UnmanagedType.LPWStr)] string n);
    [PreserveSig] int SetSource([MarshalAs(UnmanagedType.LPWStr)] string s);
    [PreserveSig] int SetReferrer([MarshalAs(UnmanagedType.LPWStr)] string r);
    [PreserveSig] int CheckPolicy();
    [PreserveSig] int Prompt(IntPtr h, int p, out int a);
    [PreserveSig] int Save();
}
public static class Bajada {
    public static int Guardar(string ruta, string origen) {
        var a = (IAttachmentExecute)Activator.CreateInstance(Type.GetTypeFromCLSID(new Guid("4125dd96-e03a-4103-8f70-e0597d803b9c")));
        var g = new Guid("6f1c2b0a-3c1e-4f6e-9a55-0d6d1c5f7a11");
        a.SetClientGuid(ref g);
        a.SetLocalPath(ruta);
        a.SetSource(origen);
        return a.Save();
    }
}
'@
function Bajar($f) {
    $r = [Bajada]::Guardar($f, "https://github.com/$env:GITHUB_REPOSITORY/releases/download/cuarentena/$(Split-Path $f -Leaf)")
    Start-Sleep 2
    $sigue = Test-Path $f
    Write-Host ('  como descarga: 0x{0:X8}, sigue: {1}' -f $r, $sigue)
    ($r -ne 0) -or (-not $sigue)
}

# Primero, que de verdad mira: el archivo de prueba de los antivirus (EICAR), que no es un virus, tiene que saltar.
$casa = New-Item -ItemType Directory -Force "$env:RUNNER_TEMP\defender"
Set-MpPreference -DisableRealtimeMonitoring $true
$eicar = 'X5O!P%@AP[4\PZX54(P^)7CC)7}$' + 'EICAR-STANDARD-ANTIVIRUS-' + 'TEST-FILE!$H+H*'
foreach ($n in 'uno', 'dos') { Set-Content -NoNewline -Encoding ascii -Path "$casa\$n.com" -Value $eicar }
Write-Host '===== archivo de prueba'
if (-not (Analizar "$casa\uno.com")) { throw 'Defender no ve ni el archivo de prueba: esto no comprueba nada' }
Set-MpPreference -DisableRealtimeMonitoring $false
Start-Sleep 5
$ve_descargas = Bajar "$casa\dos.com"
Get-MpComputerStatus | Format-List AntivirusEnabled, RealTimeProtectionEnabled, IoavProtectionEnabled, AntivirusSignatureVersion

$marcados = @()
foreach ($f in $archivos) {
    Write-Host "===== $f"
    if (Analizar $f) { $marcados += $f; continue }
    $copia = "$casa\$(Split-Path $f -Leaf)"
    Copy-Item $f $copia
    if (Bajar $copia) { $marcados += $f }
}
if (-not $ve_descargas) { Write-Host '::warning::Defender no ha cortado la descarga de prueba: lo de «como descarga» no cuenta' }
if ($marcados) {
    Get-MpThreatDetection | Format-List
    Get-MpThreat | Format-List
    throw "Defender marca: $marcados"
}
Write-Host 'Defender no marca nada.'
exit 0
