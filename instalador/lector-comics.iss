; Instalador de Windows del lector de cómics (Inno Setup 6).
;
; No se compila a mano: lo hace `crear_instalador.ps1`, que antes prepara en `Origen` el
; programa y las DLL de Visual C++ que necesita, y pasa la versión.
;
; Se instala solo para el usuario que lo ejecuta, sin pedir permisos de administrador, en
; la misma carpeta que `instalar.ps1` (%LOCALAPPDATA%\Programs\LectorComics). Desinstalar
; quita el programa pero no la biblioteca, el progreso ni las preferencias.

#ifndef Version
  #define Version "0.0.0"
#endif
#ifndef Origen
  #define Origen "..\target\instalador"
#endif

[Setup]
; No cambiar nunca: es lo que reconoce una instalación anterior para actualizarla.
AppId={{CCC25934-18EA-444F-88C6-85B7ED459E5A}
AppName=Lector de cómics
AppVersion={#Version}
AppVerName=Lector de cómics {#Version}
DefaultDirName={autopf}\LectorComics
DefaultGroupName=Lector de cómics
DisableProgramGroupPage=yes
DisableDirPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
SetupIconFile=..\assets\icono.ico
UninstallDisplayIcon={app}\LectorComics.exe
UninstallDisplayName=Lector de cómics
OutputDir=..\target\instalador-salida
OutputBaseFilename=Instalar Lector de comics {#Version}
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
; Si el lector está abierto al actualizar, se pide cerrarlo.
CloseApplications=yes

[Languages]
Name: "es"; MessagesFile: "compiler:Languages\Spanish.isl"

[Tasks]
Name: "escritorio"; Description: "Crear un acceso directo en el escritorio"; GroupDescription: "Accesos directos:"

[Files]
Source: "{#Origen}\LectorComics.exe"; DestDir: "{app}"; Flags: ignoreversion
; Las DLL de Visual C++ junto al programa, para que arranque aunque el equipo no tenga
; instalado el "Visual C++ Redistributable".
Source: "{#Origen}\msvcp140.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Origen}\vcruntime140.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Origen}\vcruntime140_1.dll"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Lector de cómics"; Filename: "{app}\LectorComics.exe"; Comment: "Lee y organiza tus cómics"
Name: "{autodesktop}\Lector de cómics"; Filename: "{app}\LectorComics.exe"; Comment: "Lee y organiza tus cómics"; Tasks: escritorio

[Run]
Filename: "{app}\LectorComics.exe"; Description: "Abrir el lector de cómics"; Flags: nowait postinstall skipifsilent
