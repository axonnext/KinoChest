; What KinoChest Setup and the KinoChest uninstaller have in common: the same look, the same
; 64-bit Windows and administrator rights, and never both at work at the same time.
; build.ps1 passes the release number as KC_RELEASE. It compiles each script in a folder that
; holds this file, the pictures, the icon and the engine.
!ifndef KC_RELEASE
 !error "Run installer/build.ps1. It passes the release number and prepares the files."
!endif
Unicode true
Target amd64-unicode
RequestExecutionLevel admin
ManifestDPIAware true
SetCompressor /SOLID lzma
SetCompressorDictSize 32
CRCCheck force
!include MUI2.nsh
!include LogicLib.nsh
!include nsDialogs.nsh
!include WinMessages.nsh
!define REG "Software\Microsoft\Windows\CurrentVersion\Uninstall\KinoChest.x64"
; The names in KinoChest's Start menu folder. Windows 10 and 11 leave a shortcut out of the
; Start menu when its name begins with "Uninstall" and a space. This one has a no-break space.
!define START_FOLDER "$SMPROGRAMS\KinoChest"
!define START_KINOCHEST "${START_FOLDER}\KinoChest.lnk"
!define START_UNINSTALL "${START_FOLDER}\Uninstall${U+00A0}KinoChest.lnk"
!define START_HELP "${START_FOLDER}\Help.lnk"
!define DESKTOP_KINOCHEST "$DESKTOP\KinoChest.lnk"
!define MUI_ICON "icon.ico"
!define MUI_UNICON "icon.ico"
!define MUI_ABORTWARNING
!define MUI_UNABORTWARNING
!define MUI_HEADERIMAGE
!define MUI_HEADERIMAGE_RIGHT
!define MUI_HEADERIMAGE_BITMAP "header.bmp"
!define MUI_WELCOMEFINISHPAGE_BITMAP "welcome.bmp"
!define MUI_UNWELCOMEFINISHPAGE_BITMAP "welcome.bmp"
!define MUI_BGCOLOR "FFFFFF"
!define MUI_TEXTCOLOR "14383A"
!define MUI_INSTFILESPAGE_COLORS "A7F3DE 102C34"

Var registered
Var btn
Var detailsBox
Var stateLabel
Var titleFont

; One at a time, on all desktops. The handle closes with the program.
!macro guard
 SetRegView 64
 SetShellVarContext all
 System::Call 'kernel32::CreateMutexW(p 0,i 0,w "Global\KinoChestSetup")p.r0 ?e'
 Pop $1
 ${If} $1 = 183
 ${OrIf} $0 = 0
   MessageBox MB_ICONSTOP "KinoChest Setup or the KinoChest uninstaller is already running." /SD IDOK
   SetErrorLevel 10
   Quit
 ${EndIf}
 ReadRegStr $registered HKLM "${REG}" "InstallLocation"
 CreateFont $titleFont "Segoe UI" 10 650
!macroend

; Windows cannot delete the folder a program is working in. Step out of the
; temporary folder after unpacking, so that nothing is left of it on exit.
!macro unpackEngine
 InitPluginsDir
 SetOutPath "$PLUGINSDIR"
 File "engine.exe"
 SetOutPath "$TEMP"
!macroend

; The Modern UI page host (1018) is 300 x 140 dialog units.
; Keep the last 8 units clear of the footer, including on the uninstall page.
!macro panel
 nsDialogs::Create 1018
 Pop $0
 ${If} $0 == error
   MessageBox MB_ICONSTOP "Windows could not create the setup page." /SD IDOK
   SetErrorLevel 15
   Quit
 ${EndIf}
!macroend

!macro caption y title
 ${NSD_CreateLabel} 0 ${y}u 100% 15u "${title}"
 Pop $stateLabel
 SendMessage $stateLabel ${WM_SETFONT} $titleFont 1
 SetCtlColors $stateLabel 00675E transparent
!macroend

!macro text y height title
 ${NSD_CreateLabel} 0 ${y}u 100% ${height}u "${title}"
 Pop $0
!macroend

!macro report y height
 nsDialogs::CreateControl EDIT "${DEFAULT_STYLES}|${WS_TABSTOP}|${WS_VSCROLL}|${ES_MULTILINE}|${ES_READONLY}|${ES_AUTOVSCROLL}" "${WS_EX_CLIENTEDGE}" 0 ${y}u 100% ${height}u ""
 Pop $detailsBox
 SetCtlColors $detailsBox 183B40 F3FAF8
!macroend
