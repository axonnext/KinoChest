; Uninstall KinoChest for Windows x64: a program of its own that removes everything related to
; KinoChest. Setup carries it and installs it with KinoChest, for the Start menu and Windows'
; Installed apps.
!include "wizard.nsh"
!include FileFunc.nsh
!include Integration.nsh
Name "KinoChest"
UninstallCaption "Uninstall KinoChest"
BrandingText "KinoChest ${KC_RELEASE}"
VIProductVersion "${KC_RELEASE}.0"
VIAddVersionKey "ProductName" "KinoChest"
VIAddVersionKey "FileDescription" "Uninstall KinoChest"
VIAddVersionKey "FileVersion" "${KC_RELEASE}"
VIAddVersionKey "ProductVersion" "${KC_RELEASE}"
VIAddVersionKey "LegalCopyright" "Copyright 2026 Michael Lauzon"
ShowUninstDetails show

; NSIS builds an uninstaller only inside an installer. Keep the uninstaller, and nothing of the
; installer around it.
OutFile "wrapper.exe"
!ifdef NSIS_WIN32_MAKENSIS
 !uninstfinalize 'copy /b /y "%1" "Uninstall KinoChest.exe"' = 0
!else
 !uninstfinalize 'cp "%1" "Uninstall KinoChest.exe"' = 0
!endif
Section
 WriteUninstaller "$EXEDIR\Uninstall KinoChest.exe"
SectionEnd

Var status
Var result
Var summaryText

!define MUI_WELCOMEPAGE_TITLE "Uninstall KinoChest"
!define MUI_WELCOMEPAGE_TEXT "This removes from this computer:$\r$\n$\r$\n•  The application and its folders$\r$\n•  Settings and API keys$\r$\n•  Library catalogues and watched history$\r$\n•  Cached posters and other application data$\r$\n•  Desktop and Start menu shortcuts$\r$\n•  Registry entries and installation records$\r$\n$\r$\nYour movie and television files remain untouched.$\r$\n$\r$\nClose KinoChest before you continue."
!insertmacro MUI_UNPAGE_WELCOME
UninstPage custom un.checks un.requireReady
!define MUI_UNCONFIRMPAGE_TEXT_TOP "Remove KinoChest and delete everything in the folder below? This includes your settings, API keys, catalogues, watched history, exports and posters. It cannot be undone."
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!define MUI_FINISHPAGE_TITLE "KinoChest is uninstalled"
!define MUI_FINISHPAGE_TEXT "$summaryText"
!define MUI_FINISHPAGE_NOREBOOTSUPPORT
!insertmacro MUI_UNPAGE_FINISH
!insertmacro MUI_LANGUAGE English

Function un.onInit
 ; This is a copy in the temporary folder, so that the original can go. Windows deletes the
 ; copy when it restarts. NSIS lists its folder ahead of the file, so list the folder again
 ; for when it is empty.
 ${GetFileName} "$EXEDIR" $0
 StrCpy $0 $0 4
 ${If} $0 == "~nsu"
   System::Call 'kernel32::MoveFileExW(w "$EXEDIR", p 0, i 4)'
 ${EndIf}
 !insertmacro guard
 ; Windows runs a copy from the temporary folder. KinoChest is always in this one.
 StrCpy $INSTDIR "$PROGRAMFILES64\KinoChest"
 !insertmacro unpackEngine
 ${If} $registered != ""
 ${AndIf} $registered != $INSTDIR
   MessageBox MB_ICONSTOP "Windows lists KinoChest in another folder, $registered. This uninstaller only removes $INSTDIR." /SD IDOK
   SetErrorLevel 12
   Quit
 ${EndIf}
 Call un.look
 ${If} $status == 4
 ${AndIf} $registered == ""
 ${AndIfNot} ${FileExists} "${DESKTOP_KINOCHEST}"
 ${AndIfNot} ${FileExists} "${START_FOLDER}\*.*"
   MessageBox MB_ICONINFORMATION "KinoChest is not on this computer." /SD IDOK
   SetErrorLevel 0
   Quit
 ${EndIf}
FunctionEnd

; Status 0: ready. 4: the folder is gone, but Windows can still list KinoChest or its shortcuts.
Function un.look
 nsExec::ExecToStack '"$PLUGINSDIR\engine.exe" check'
 Pop $status
 Pop $result
FunctionEnd

Function un.show
 Call un.look
 ${NSD_SetText} $detailsBox "$result$\r$\n$INSTDIR"
 GetDlgItem $btn $HWNDPARENT 1
 ${If} $status == 0
 ${OrIf} $status == 4
   EnableWindow $btn 1
 ${Else}
   EnableWindow $btn 0
 ${EndIf}
FunctionEnd

Function un.retry
 Pop $0
 Call un.show
FunctionEnd

Function un.checks
 !insertmacro MUI_HEADER_TEXT "Check before uninstalling" "KinoChest has to be closed."
 !insertmacro panel
 !insertmacro caption 0 "KinoChest's folder"
 !insertmacro report 17 43
 !insertmacro caption 65 "What will be deleted"
 !insertmacro text 81 29 "Everything in this folder, with the shortcuts, registry entries and installation records. Your movie and television files remain untouched."
 ${NSD_CreateButton} 0 115u 93u 17u "Check &again"
 Pop $0
 ${NSD_OnClick} $0 un.retry
 Call un.show
 nsDialogs::Show
FunctionEnd

Function un.requireReady
 ${If} $status != 0
 ${AndIf} $status != 4
   Abort
 ${EndIf}
FunctionEnd

Section "Uninstall"
 Call un.look
 ${If} $status != 0
 ${AndIf} $status != 4
   MessageBox MB_ICONSTOP "KinoChest was not removed. $result" /SD IDOK
   SetErrorLevel 16
   Abort
 ${EndIf}
 DetailPrint "Removing KinoChest's pinned icons, folder, shortcuts and entry in Installed apps..."
 ; Windows finds a pinned icon through its shortcut. Unpin while the program is still there.
 ${UnpinShortcut} "${DESKTOP_KINOCHEST}"
 ${UnpinShortcut} "${START_KINOCHEST}"
 ${UnpinShortcut} "${START_UNINSTALL}"
 ${UnpinShortcut} "${START_HELP}"
 nsExec::ExecToStack '"$PLUGINSDIR\engine.exe" remove'
 Pop $status
 Pop $result
 DetailPrint "$result"
 ${If} $status == 7
   SetRebootFlag true
 ${ElseIf} $status != 0
   MessageBox MB_ICONSTOP "KinoChest was not removed. $result" /SD IDOK
   SetErrorLevel 20
   Abort
 ${EndIf}
 Delete /REBOOTOK "${DESKTOP_KINOCHEST}"
 RMDir /r /REBOOTOK "${START_FOLDER}"
 ClearErrors
 DeleteRegKey HKLM "${REG}"
 ${If} ${Errors}
 ${AndIf} $registered != ""
   MessageBox MB_ICONSTOP "KinoChest is removed, but Windows could not take it out of Installed apps." /SD IDOK
   SetErrorLevel 22
   Abort
 ${EndIf}
 StrCpy $summaryText "Everything related to KinoChest has been removed from this computer.$\r$\n$\r$\nYour movie and television files were not touched."
 ${If} ${RebootFlag}
   StrCpy $summaryText "KinoChest has been removed. Some of its files were still in use.$\r$\n$\r$\nRestart Windows to delete them."
   SetErrorLevel 3010
 ${EndIf}
SectionEnd
