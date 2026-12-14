# Crea el instalador de Windows del lector, para dárselo a otra persona: un solo .exe que
# se instala con doble clic, sin permisos de administrador, con accesos directos y
# desinstalador. Sale en target\instalador-salida.
#
# Hace falta Inno Setup 6 (winget install JRSoftware.InnoSetup) y lo mismo que para
# compilar la app (ver README).
#
# La versión del instalador va sin la pestaña personal "Fuentes" de Novedades, aunque
# exista src/fuentes.rs.
#
# Uso: clic derecho > "Ejecutar con PowerShell", o desde una terminal:
#   powershell -ExecutionPolicy Bypass -File crear_instalador.ps1

$ErrorActionPreference = "Stop"
Set-Location $PSScriptRoot

# Inno Setup se instala en un sitio u otro según si fue para todos o para un usuario.
$iscc = @(
    (Join-Path $env:LOCALAPPDATA "Programs\Inno Setup 6\ISCC.exe"),
    (Join-Path ${env:ProgramFiles(x86)} "Inno Setup 6\ISCC.exe"),
    (Join-Path $env:ProgramFiles "Inno Setup 6\ISCC.exe")
) | Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $iscc) { throw "No se encuentra Inno Setup 6. Instálalo con: winget install JRSoftware.InnoSetup" }

# Las DLL de Visual C++ que necesita el programa, de las Build Tools de Visual Studio
# (las que se usan para compilar). Se coge la versión más nueva que haya.
$crt = Get-ChildItem -Directory -ErrorAction SilentlyContinue -Path @(
    "${env:ProgramFiles(x86)}\Microsoft Visual Studio\*\*\VC\Redist\MSVC\*\x64\Microsoft.VC14*.CRT",
    "$env:ProgramFiles\Microsoft Visual Studio\*\*\VC\Redist\MSVC\*\x64\Microsoft.VC14*.CRT"
) | Sort-Object { [version]$_.Parent.Parent.Name } | Select-Object -Last 1
if (-not $crt) { throw "No se encuentran las DLL de Visual C++ (VC\Redist) de Visual Studio." }

$version = (Select-String -Path "Cargo.toml" -Pattern '^version\s*=\s*"([^"]+)"' |
    Select-Object -First 1).Matches[0].Groups[1].Value

Write-Host "Compilando la versión final sin la pestaña Fuentes..."
# cargo escribe su progreso por la salida de errores: con "Stop", PowerShell 5.1 lo
# tomaría por un fallo. Lo que cuenta es su código de salida.
$ErrorActionPreference = "Continue"
$env:LECTOR_SIN_FUENTES = "1"
cargo build --release -p comic-app
$compilado = $LASTEXITCODE
Remove-Item Env:\LECTOR_SIN_FUENTES
$ErrorActionPreference = "Stop"
if ($compilado -ne 0) { throw "La compilación ha fallado" }

# Lo que va dentro del instalador, en una carpeta aparte.
$origen = Join-Path $PSScriptRoot "target\instalador"
if (Test-Path $origen) { Remove-Item -Recurse -Force $origen }
New-Item -ItemType Directory -Force $origen | Out-Null
Copy-Item "target\release\comic-app.exe" (Join-Path $origen "LectorComics.exe")
foreach ($dll in "msvcp140.dll", "vcruntime140.dll", "vcruntime140_1.dll") {
    Copy-Item (Join-Path $crt.FullName $dll) $origen
}

Write-Host "Creando el instalador (versión $version)..."
$ErrorActionPreference = "Continue"
& $iscc /Q "/DVersion=$version" "/DOrigen=$origen" "instalador\lector-comics.iss"
$creado = $LASTEXITCODE
$ErrorActionPreference = "Stop"
if ($creado -ne 0) { throw "Inno Setup no ha podido crear el instalador" }

$salida = Join-Path $PSScriptRoot "target\instalador-salida\Instalar Lector de comics $version.exe"
Write-Host "Instalador listo: $salida"
