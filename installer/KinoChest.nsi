; KinoChest Setup for Windows x64. It carries KinoChest, its Help and the uninstaller, and installs,
; updates and repairs them. The uninstaller is a program of its own, in the uninstaller folder.
; build.ps1 also passes the two numbers of the release that Windows compares (KC_HIGH and
; KC_FIX), and the number and size of the files in the payload folder (KC_FILES and KC_BYTES).
!include "wizard.nsh"
Name "KinoChest ${KC_RELEASE}"
OutFile "KinoChest-${KC_RELEASE}-Windows-x64-Setup.exe"
BrandingText "KinoChest ${KC_RELEASE}"
InstallDir "$PROGRAMFILES64\KinoChest"
VIProductVersion "${KC_RELEASE}.0"
VIAddVersionKey "ProductName" "KinoChest"
VIAddVersionKey "FileDescription" "KinoChest Setup for Windows x64"
VIAddVersionKey "FileVersion" "${KC_RELEASE}"
VIAddVersionKey "ProductVersion" "${KC_RELEASE}"
VIAddVersionKey "LegalCopyright" "Copyright 2026 Michael Lauzon"
!include x64.nsh
!include WordFunc.nsh
!include FileFunc.nsh
ShowInstDetails show

Var mode
Var installed
Var detected
Var action
Var actionTitle
Var commandCheck
Var liveStatus
Var liveResult
Var scanResult
Var scanStatus
Var diskText
Var diskOk
Var dataText
Var requiredMB
Var sizeMB
Var tempMB
Var freeMB
Var welcomeTitle
Var welcomeText
Var reviewText
Var initialInstalled
Var initialLocation
Var initialUnknown
Var unknownVersion
Var progressTitle
Var progressText
Var windowMode

Caption "KinoChest ${KC_RELEASE} $windowMode"
Var resultTitle
Var summaryText
Var receipts
Var rMain
Var rCheck
Var rLinks
Var eligible
Var initialMode
Var instructions
Var canOpen

!define MUI_WELCOMEPAGE_TITLE "$welcomeTitle"
!define MUI_WELCOMEPAGE_TEXT "$welcomeText"
!insertmacro MUI_PAGE_WELCOME
Page custom operations chooseOperation
Page custom readiness requireReady
Page custom library
Page custom review confirmOperation
!define MUI_PAGE_HEADER_TEXT "$progressTitle"
!define MUI_PAGE_HEADER_SUBTEXT "$progressText"
!define MUI_INSTFILESPAGE_FINISHHEADER_TEXT "$resultTitle"
!define MUI_INSTFILESPAGE_FINISHHEADER_SUBTEXT "Select Next to review the report."
!define MUI_INSTFILESPAGE_ABORTHEADER_TEXT "Setup stopped"
!define MUI_INSTFILESPAGE_ABORTHEADER_SUBTEXT "Check the details below."
!insertmacro MUI_PAGE_INSTFILES
!ifdef MUI_INSTFILESPAGE_ABORTHEADER_TEXT
 !undef MUI_INSTFILESPAGE_ABORTHEADER_TEXT
!endif
!ifdef MUI_INSTFILESPAGE_ABORTHEADER_SUBTEXT
 !undef MUI_INSTFILESPAGE_ABORTHEADER_SUBTEXT
!endif
Page custom results
!define MUI_FINISHPAGE_TITLE "$resultTitle"
!define MUI_FINISHPAGE_TEXT "$summaryText"
!define MUI_FINISHPAGE_RUN
!define MUI_FINISHPAGE_RUN_TEXT "&Open KinoChest"
!define MUI_FINISHPAGE_RUN_NOTCHECKED
!define MUI_FINISHPAGE_RUN_FUNCTION openKinoChest
!define MUI_PAGE_CUSTOMFUNCTION_SHOW finishOptions
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_LANGUAGE English

!macro nextText value
 GetDlgItem $btn $HWNDPARENT 1
 ${NSD_SetText} $btn "${value}"
!macroend

Function .onInit
 ${IfNot} ${RunningX64}
   MessageBox MB_ICONSTOP "KinoChest requires 64-bit Windows." /SD IDOK
   SetErrorLevel 11
   Quit
 ${EndIf}
 !insertmacro guard
 StrCpy $INSTDIR "$PROGRAMFILES64\KinoChest"
 StrCpy $windowMode "Setup"
 StrCpy $action "deploy"
 StrCpy $commandCheck 0
 Call validate
 StrCpy $initialMode $mode
 StrCpy $initialInstalled $installed
 StrCpy $initialLocation $registered
 StrCpy $initialUnknown $unknownVersion
 StrCpy $actionTitle $mode
 StrCpy $welcomeTitle "$mode"
 StrCpy $welcomeText "KinoChest ${KC_RELEASE} for Windows x64$\r$\n$\r$\nSetup will check your computer before installing KinoChest and its offline Help in Program Files."
 ${If} $mode == "Update KinoChest"
   StrCpy $windowMode "Update"
   StrCpy $action "update"
   StrCpy $welcomeText "Installed   $installed$\r$\nNew version   ${KC_RELEASE}"
   StrCpy $welcomeText "$welcomeText$\r$\n$\r$\nThis updates the program and Help in place. Your settings and data stay unchanged."
   StrCpy $welcomeText "$welcomeText$\r$\n$\r$\nSelect Next to check for open files."
 ${ElseIf} $eligible == 1
   StrCpy $windowMode "Maintenance"
   StrCpy $welcomeTitle "Maintain KinoChest"
   StrCpy $welcomeText "KinoChest $installed is installed.$\r$\n$\r$\nCheck files, repair KinoChest or restore shortcuts.$\r$\n$\r$\nYour library and settings stay in place."
 ${ElseIf} $mode == "Repair KinoChest"
   StrCpy $welcomeText "Setup can repair KinoChest ${KC_RELEASE} and its offline Help. Setup will check for open files."
 ${ElseIf} $unknownVersion == 1
   StrCpy $welcomeTitle "Check KinoChest"
   StrCpy $welcomeText "Windows could not read the installed version. You will be asked before any program files are replaced."
 ${EndIf}
 ${GetParameters} $0
 ClearErrors
 ${GetOptions} "$0" "/VERIFY" $1
 ${IfNot} ${Errors}
   StrCpy $windowMode "Verification"
   StrCpy $commandCheck 1
   StrCpy $action "check"
   StrCpy $actionTitle "Check installed files"
   StrCpy $welcomeTitle "Check KinoChest"
   StrCpy $welcomeText "Compare the installed program and Help files with KinoChest ${KC_RELEASE}. No files or settings will be changed."
 ${EndIf}
 ; Round up the real payload, leaving room for file-system overhead.
 System::Int64Op ${KC_BYTES} + 1048575
 Pop $0
 System::Int64Op $0 / 1048576
 Pop $sizeMB
 IntOp $requiredMB $sizeMB + 4
 IntOp $tempMB $sizeMB + 4
 !insertmacro unpackEngine
 ; The engine works from this list of the files that Setup installs.
 SetOutPath "$PLUGINSDIR"
 File "manifest.txt"
 SetOutPath "$TEMP"
FunctionEnd

Function validate
 ; Refresh both sources on commit, including when Back was used.
 ReadRegStr $registered HKLM "${REG}" "InstallLocation"
 StrCpy $unknownVersion 0
 StrCpy $mode "Install KinoChest"
 StrCpy $installed ""
 StrCpy $detected "No installed program detected"
 StrCpy $eligible 0
 ${If} $registered != ""
 ${AndIf} $registered != $INSTDIR
 MessageBox MB_ICONSTOP "The registered folder does not match 64-bit Program Files. Check the existing installation before continuing." /SD IDOK
 SetErrorLevel 12
 Quit
 ${EndIf}
 ; A damaged or missing executable must not bypass the registered version.
 ${If} $registered == $INSTDIR
 ClearErrors
 ReadRegStr $2 HKLM "${REG}" "DisplayVersion"
 ${If} $2 != ""
 StrCpy $installed $2
 StrCpy $detected "Registered version   ·   $installed"
 ${VersionCompare} "$2" "${KC_RELEASE}" $3
 ${If} $3 == 1
 Goto newer
 ${EndIf}
 ; Missing EXE: distinguish a real version change from same-version maintenance.
 ${If} $3 == 0
   StrCpy $eligible 1
   StrCpy $mode "Repair installed files"
 ${Else}
   IfFileExists "$INSTDIR\kinochest.exe" probeInstalled upgrade
 ${EndIf}
 ${EndIf}
 ClearErrors
 ${EndIf}
 IfFileExists "$INSTDIR\kinochest.exe" 0 done
 probeInstalled:
 ClearErrors
 GetDLLVersion "$INSTDIR\kinochest.exe" $0 $1
 IfErrors unknown
 IntOp $3 $0 >> 16
 IntOp $4 $0 & 0xFFFF
 IntOp $5 $1 >> 16
 StrCpy $installed "$3.$4.$5"
 StrCpy $detected "Installed   ·   $installed"
 IntCmpU $0 ${KC_HIGH} low upgrade newer
 low:
 IntCmpU $5 ${KC_FIX} repair upgrade newer
 newer:
 MessageBox MB_ICONSTOP "A newer version of KinoChest is already installed. Setup will leave it unchanged." /SD IDOK
 SetErrorLevel 13
 Quit
 unknown:
 StrCpy $unknownVersion 1
 ; A registered program can be updated. Require consent
 ; before replacing an unreadable executable. Never do this silently.
 ${If} $installed != ""
 ${AndIf} $eligible == 0
   Goto upgrade
 ${EndIf}
 StrCpy $mode "Replace an unversioned copy"
 StrCpy $detected "The installed executable has no readable version."
 Goto done
 repair:
 StrCpy $mode "Repair KinoChest"
 ${If} $registered == $INSTDIR
   StrCpy $eligible 1
 ${EndIf}
 Goto done
 upgrade:
 StrCpy $mode "Update KinoChest"
 StrCpy $eligible 0
 done:
 SetErrorLevel 0
FunctionEnd
Function operations
 ${If} $eligible != 1
 ${OrIf} $commandCheck == 1
   Abort
 ${EndIf}
 !insertmacro MUI_HEADER_TEXT "Maintain KinoChest" "Select one action for this installation."
 !insertmacro panel
 !insertmacro caption 0 "Installed   ·   $installed"
 ${NSD_CreateRadioButton} 0 17u 100% 12u "&Repair program and Help"
 Pop $rMain
 !insertmacro text 30 12 "       Restore damaged files and rebuild shortcuts."
 ${NSD_CreateRadioButton} 0 47u 100% 12u "&Check installed files"
 Pop $rCheck
 !insertmacro text 60 12 "       Compare files with this release without changing them."
 ${NSD_CreateRadioButton} 0 77u 100% 12u "Restore &shortcuts only"
 Pop $rLinks
 !insertmacro text 90 12 "       Check files before recreating desktop and Start menu links."
 ${Switch} $action
   ${Case} "check"
     ${NSD_Check} $rCheck
     ${Break}
   ${Case} "links"
     ${NSD_Check} $rLinks
     ${Break}
   ${Default}
     ${NSD_Check} $rMain
 ${EndSwitch}
 nsDialogs::Show
FunctionEnd

Function chooseOperation
 StrCpy $action "deploy"
 StrCpy $actionTitle $mode
 ${NSD_GetState} $rCheck $0
 ${If} $0 == ${BST_CHECKED}
   StrCpy $action "check"
   StrCpy $actionTitle "Check installed files"
 ${EndIf}
 ${NSD_GetState} $rLinks $0
 ${If} $0 == ${BST_CHECKED}
   StrCpy $action "links"
   StrCpy $actionTitle "Restore shortcuts"
 ${EndIf}
FunctionEnd

; Work with 64-bit byte counters, even when the system drive is larger than 2 TiB.
Function diskSpace
 StrCpy $diskOk 0
 StrCpy $diskText "Windows could not report available space. Check the drives and retry."
 System::Call 'kernel32::GetDiskFreeSpaceExW(w "$PROGRAMFILES64", *l .r1, p 0, p 0)i.r0'
 StrCmp $0 0 done
 System::Int64Op $1 / 1048576
 Pop $freeMB
 System::Call 'kernel32::GetDiskFreeSpaceExW(w "$PLUGINSDIR", *l .r1, p 0, p 0)i.r0'
 StrCmp $0 0 done
 System::Int64Op $1 / 1048576
 Pop $2
 ${GetRoot} "$PROGRAMFILES64" $3
 ${GetRoot} "$PLUGINSDIR" $4
 ${If} $3 == $4
   IntOp $5 $requiredMB + $tempMB
   StrCpy $diskText "$3   $freeMB MiB available   /   $5 MiB needed during setup"
   ${If} $freeMB L< $5
     Return
   ${EndIf}
 ${Else}
   StrCpy $diskText "$3   $freeMB MiB free, $requiredMB MiB needed.   $4   $2 MiB free, $tempMB MiB needed."
   ${If} $freeMB L< $requiredMB
   ${OrIf} $2 L< $tempMB
     Return
   ${EndIf}
 ${EndIf}
 StrCpy $diskOk 1
 done:
FunctionEnd

; This also runs just before the operation. Never rely on an earlier page result.
Function inspect
 StrCpy $liveStatus 0
 StrCpy $scanStatus 0
 StrCpy $scanResult ""
 StrCpy $diskText "No program files will be written."
 StrCpy $liveResult "The check leaves all installed files unchanged."
 ${If} $action != "check"
   ${If} $action == "update"
     nsExec::ExecToStack '"$PLUGINSDIR\engine.exe" preflight "$INSTDIR" update'
   ${ElseIf} $registered == $INSTDIR
     nsExec::ExecToStack '"$PLUGINSDIR\engine.exe" preflight "$INSTDIR" repair'
   ${Else}
     nsExec::ExecToStack '"$PLUGINSDIR\engine.exe" preflight "$INSTDIR"'
   ${EndIf}
   Pop $liveStatus
   Pop $liveResult
   ${If} $liveStatus != 0
     ${If} $liveResult == ""
       StrCpy $liveResult "Could not run the setup checks. Retry or reopen this installer."
     ${EndIf}
     StrCpy $diskText "Resolve the issue above, then run the checks again."
     Return
   ${EndIf}
 ${EndIf}
 ${If} $action == "deploy"
 ${OrIf} $action == "update"
   Call diskSpace
   ${If} $diskOk != 1
     StrCpy $liveStatus 5
     StrCpy $liveResult "Setup needs free space for unpacking and verifying the new files."
     Return
   ${EndIf}
 ${EndIf}
 ${If} $action == "check"
 ${OrIf} $action == "links"
 ${OrIf} $eligible == 1
   nsExec::ExecToStack '"$PLUGINSDIR\engine.exe" audit "$INSTDIR"'
   Pop $scanStatus
   Pop $scanResult
   ${If} $scanStatus != 0
   ${AndIf} $scanStatus != 4
     StrCpy $liveStatus 5
     StrCpy $liveResult "Could not complete the integrity check. Retry or reopen Setup."
   ${ElseIf} $scanStatus != 0
   ${AndIf} $action == "links"
     StrCpy $liveStatus 5
     StrCpy $liveResult "Go back and choose Repair program and Help before restoring shortcuts."
   ${EndIf}
 ${EndIf}
FunctionEnd

Function updateChecks
 GetDlgItem $btn $HWNDPARENT 1
 EnableWindow $btn 0
 ${NSD_SetText} $stateLabel "Checking your computer…"
 System::Call 'user32::UpdateWindow(p $stateLabel)'
 Call inspect
 ${If} $liveStatus != 0
   ${NSD_SetText} $stateLabel "Action needed"
   SetCtlColors $stateLabel 962F17 transparent
 ${Else}
   EnableWindow $btn 1
   ${If} $scanStatus == 4
     ${NSD_SetText} $stateLabel "Differences found"
     SetCtlColors $stateLabel 8A5100 transparent
   ${Else}
     ${NSD_SetText} $stateLabel "Checks passed"
     SetCtlColors $stateLabel 00675E transparent
   ${EndIf}
 ${EndIf}
 ${NSD_SetText} $detailsBox "$liveResult$\r$\n$diskText$\r$\n$scanResult"
FunctionEnd

Function retryChecks
 Pop $0
 Call updateChecks
FunctionEnd

Function copyDetails
 Pop $0
 SendMessage $detailsBox ${EM_SETSEL} 0 -1
 SendMessage $detailsBox ${WM_COPY} 0 0
 SendMessage $detailsBox ${EM_SETSEL} 0 0
FunctionEnd

Function readiness
 ${If} $action == "update"
   !insertmacro MUI_HEADER_TEXT "Update KinoChest" "Checking your computer for version ${KC_RELEASE}."
 ${Else}
   !insertmacro MUI_HEADER_TEXT "System checks" "$actionTitle   /   Windows x64"
 ${EndIf}
 !insertmacro panel
 !insertmacro caption 0 "Checking your computer…"
 !insertmacro report 18 72
 ${NSD_CreateButton} 0 96u 93u 17u "Check &again"
 Pop $0
 ${NSD_OnClick} $0 retryChecks
 ${NSD_CreateButton} 100u 96u 93u 17u "&Copy details"
 Pop $0
 ${NSD_OnClick} $0 copyDetails
 !insertmacro text 120 12 "You can still go back or cancel."
 Call updateChecks
 nsDialogs::Show
FunctionEnd

Function requireReady
 ${If} $liveStatus != 0
   Abort
 ${EndIf}
FunctionEnd

Function library
 ; Show library locations during initial installation only.
 ${If} $action != "deploy"
 ${OrIf} $mode != "Install KinoChest"
   Abort
 ${EndIf}
 !insertmacro MUI_HEADER_TEXT "Your KinoChest library" "Where KinoChest keeps your files."
 !insertmacro panel
 ${If} ${FileExists} "$INSTDIR\data\catalogue\*.*"
   !insertmacro caption 0 "Keep the installed library"
   StrCpy $dataText "KinoChest will use the existing catalogue. Your matches, ratings and watched history stay in place."
 ${Else}
   !insertmacro caption 0 "Your library files"
   StrCpy $dataText "Open KinoChest from the desktop or Start menu. Choose Add Library from the Library menu to select your videos."
 ${EndIf}
 !insertmacro text 16 28 "$dataText"
 !insertmacro caption 46 "Settings"
 !insertmacro text 62 18 "$INSTDIR\settings.axn2"
 !insertmacro caption 81 "Catalogue, API keys and posters"
 !insertmacro text 97 18 "$INSTDIR\data"
 !insertmacro text 120 12 "Your video files stay where they are."
 nsDialogs::Show
FunctionEnd

Function review
 StrCpy $reviewText "$detected$\r$\nThis package   ·   ${KC_RELEASE}"
 ${If} $action == "update"
   !insertmacro MUI_HEADER_TEXT "Update KinoChest" "Confirm the version change."
 ${Else}
   !insertmacro MUI_HEADER_TEXT "Review your choices" "$actionTitle"
 ${EndIf}
 !insertmacro panel
 !insertmacro caption 0 "$actionTitle"
 !insertmacro text 16 22 "$reviewText"
 !insertmacro caption 41 "Program folder"
 !insertmacro text 57 19 "$INSTDIR"
 !insertmacro caption 78 "Changes"
 StrCpy $progressText "Please wait while Setup checks the files."
 ${Switch} $action
   ${Case} "update"
     StrCpy $instructions "Update the program and offline Help in place. Settings, catalogue, API keys and posters stay unchanged."
     StrCpy $progressTitle "Updating KinoChest"
     StrCpy $progressText "Updating to ${KC_RELEASE} and verifying files."
     !insertmacro nextText "&Update"
     ${Break}
   ${Case} "check"
     StrCpy $instructions "Verify ${KC_FILES} program files and the installation record. Nothing will be changed."
     StrCpy $progressTitle "Checking KinoChest"
     !insertmacro nextText "&Verify"
     ${Break}
   ${Case} "links"
     StrCpy $instructions "Restore the desktop and Start menu shortcuts after checking the program files."
     StrCpy $progressTitle "Restoring shortcuts"
     !insertmacro nextText "&Restore"
     ${Break}
   ${Default}
     ${If} $eligible == 1
     ${OrIf} $mode == "Repair KinoChest"
       StrCpy $instructions "Check ${KC_FILES} files, repair missing or changed files and restore shortcuts."
       StrCpy $progressTitle "Repairing KinoChest"
       !insertmacro nextText "&Repair"
     ${Else}
       StrCpy $instructions "Install KinoChest and Help ($sizeMB MiB), verify the files and create desktop and Start menu shortcuts."
       StrCpy $progressTitle "Installing KinoChest"
       !insertmacro nextText "&Install"
     ${EndIf}
 ${EndSwitch}
 !insertmacro text 94 38 "$instructions"
 nsDialogs::Show
FunctionEnd

Function confirmOperation
 ${If} $unknownVersion == 1
 ${AndIf} $action != "check"
 ${AndIf} $action != "links"
   MessageBox MB_YESNO|MB_ICONEXCLAMATION|MB_DEFBUTTON2 "Windows could not identify the installed version. Replace the program and keep your library?" /SD IDNO IDYES confirmed
   Abort
 ${EndIf}
 confirmed:
FunctionEnd

!macro execute action
 ClearErrors
 !if "${action}" == "update"
   nsExec::ExecToStack '"$PLUGINSDIR\engine.exe" update "$INSTDIR"'
 !else if "${action}" == "install"
   nsExec::ExecToStack '"$PLUGINSDIR\engine.exe" install "$INSTDIR" "$EXEDIR\kinochest.exe"'
 !else
   nsExec::ExecToStack '"$PLUGINSDIR\engine.exe" ${action} "$INSTDIR"'
 !endif
 Pop $0
 Pop $1
 DetailPrint "$1"
 ${If} $0 != 0
   MessageBox MB_ICONSTOP "Setup could not finish. $1" /SD IDOK
   SetErrorLevel 20
   Abort
 ${EndIf}
 StrCpy $scanResult $1
!macroend

; Use the same shortcut writer for repairs and the links-only operation.
Function shortcuts
 ClearErrors
 SetOutPath "$INSTDIR"
 CreateDirectory "${START_FOLDER}"
 CreateShortcut "${DESKTOP_KINOCHEST}" "$INSTDIR\kinochest.exe"
 CreateShortcut "${START_KINOCHEST}" "$INSTDIR\kinochest.exe"
 CreateShortcut "${START_UNINSTALL}" "$INSTDIR\Uninstall KinoChest.exe"
 CreateShortcut "${START_HELP}" "$INSTDIR\KCW_Help.html"
 ${If} ${Errors}
   MessageBox MB_ICONSTOP "Windows could not finish creating the shortcuts. Check permissions and run Setup again." /SD IDOK
   SetErrorLevel 21
   Abort
 ${EndIf}
FunctionEnd

Function results
 !insertmacro MUI_HEADER_TEXT "$resultTitle" "Review or copy your setup report."
 !insertmacro panel
 !insertmacro caption 0 "$actionTitle"
 !insertmacro report 17 92
 ${NSD_SetText} $detailsBox "KinoChest ${KC_RELEASE}  ·  Windows x64$\r$\n$actionTitle$\r$\n$INSTDIR$\r$\n$scanResult$\r$\n$receipts"
 ${NSD_CreateButton} 0 115u 95u 17u "&Copy details"
 Pop $0
 ${NSD_OnClick} $0 copyDetails
 nsDialogs::Show
FunctionEnd

Function finishOptions
 ${If} $canOpen != 1
   ShowWindow $mui.FinishPage.Run ${SW_HIDE}
   GetDlgItem $btn $HWNDPARENT 1
   ${NSD_SetFocus} $btn
 ${EndIf}
FunctionEnd

; MUI calls this only on Finish with Open KinoChest checked. The elevated
; installer must never start the application under its administrator account.
Function openKinoChest
 ${If} ${Silent}
 ${OrIf} $canOpen != 1
   Return
 ${EndIf}
 StrCpy $canOpen 0
 nsExec::ExecToStack /TIMEOUT=10000 '"$PLUGINSDIR\engine.exe" open "$INSTDIR"'
 Pop $0
 Pop $1
 ${If} $0 != 0
   MessageBox MB_ICONEXCLAMATION|MB_OK "Setup finished, but Windows could not open KinoChest. Use the desktop or Start menu shortcut from the account that owns the library."
 ${EndIf}
FunctionEnd

Section "KinoChest"
 StrCpy $canOpen 0
 DetailPrint "Checking installation state..."
 Call validate
 ${If} $initialMode != $mode
 ${OrIf} $initialInstalled != $installed
 ${OrIf} $initialLocation != $registered
 ${OrIf} $initialUnknown != $unknownVersion
   MessageBox MB_ICONSTOP "The installation has changed. Reopen Setup to review the current installation." /SD IDOK
   SetErrorLevel 14
   Abort
 ${EndIf}
 ${If} $eligible != 1
 ${AndIf} $action == "links"
   SetErrorLevel 14
   Abort
 ${EndIf}
 ${If} $unknownVersion == 1
 ${AndIf} $action != "check"
 ${AndIf} ${Silent}
   SetErrorLevel 14
   Abort
 ${EndIf}
 Call inspect
 ${If} $liveStatus != 0
   DetailPrint "$liveResult $diskText"
   MessageBox MB_ICONSTOP "$liveResult$\r$\n$diskText" /SD IDOK
   SetErrorLevel 16
   Abort
 ${EndIf}
 SetErrorLevel 0
 ${If} $action == "check"
   DetailPrint "$scanResult"
   StrCpy $receipts "No files or shortcuts changed."
   ${If} $scanStatus == 0
     StrCpy $resultTitle "Verification passed"
     StrCpy $summaryText "The program, Help and uninstaller match this release, and the installation record is valid.$\r$\n$\r$\n$receipts"
   ${Else}
     StrCpy $resultTitle "Differences found"
     StrCpy $summaryText "Run the matching version of Setup and choose Repair program and Help to correct damaged or missing files.$\r$\n$\r$\n$receipts"
     SetErrorLevel 4
   ${EndIf}
   Goto finished
 ${EndIf}
 ${If} $action == "links"
   DetailPrint "Restoring desktop and Start menu shortcuts..."
   Call shortcuts
   StrCpy $resultTitle "Shortcuts restored"
   StrCpy $receipts "Desktop and Start menu shortcuts restored. Program files unchanged."
   StrCpy $summaryText "KinoChest is on your desktop and in the Start menu, with Help and Uninstall KinoChest.$\r$\n$\r$\nYour library and program files have not changed."
   Goto finished
 ${EndIf}

 DetailPrint "Unpacking ${KC_FILES} program, Help and reference files..."
 SetOutPath "$PLUGINSDIR\payload"
 File "payload\kinochest.exe" "payload\Uninstall KinoChest.exe" "payload\KCW_Help.html" "payload\KinoChest-GPLv3.txt" "payload\THIRD-PARTY-NOTICES.txt"
 SetOutPath "$PLUGINSDIR\payload\resources"
 File "payload\resources\LICENSE-UNICODE.txt" "payload\resources\region-codes.axn2"
 SetOutPath "$PLUGINSDIR\payload\Help"
 File "payload\Help\*"
 SetOutPath "$TEMP"
 DetailPrint "Checking SHA-256 digests and applying the verified files..."
 ${If} $action == "update"
   DetailPrint "Updating $installed to ${KC_RELEASE} without changing settings or data..."
   !insertmacro execute update
 ${ElseIf} $registered == $INSTDIR
   !insertmacro execute repair
 ${Else}
   !insertmacro execute install
 ${EndIf}
 DetailPrint "Confirming the installation before registering shortcuts..."
 nsExec::ExecToStack '"$PLUGINSDIR\engine.exe" verify "$INSTDIR"'
 Pop $0
 Pop $1
 ${If} $0 != 0
   DetailPrint "$1"
   MessageBox MB_ICONSTOP "The final file check failed. $1 Run Setup again to repair the installation." /SD IDOK
   SetErrorLevel 23
   Abort
 ${EndIf}
 DetailPrint "Registering KinoChest in Installed apps..."
 SetOutPath "$INSTDIR"
 ${GetSize} "$PLUGINSDIR\payload" "/S=0K" $2 $3 $4
 ClearErrors
 WriteRegStr HKLM "${REG}" "DisplayName" "KinoChest"
 WriteRegStr HKLM "${REG}" "Publisher" "Michael Lauzon"
 WriteRegStr HKLM "${REG}" "DisplayVersion" "${KC_RELEASE}"
 WriteRegStr HKLM "${REG}" "InstallLocation" "$INSTDIR"
 WriteRegStr HKLM "${REG}" "DisplayIcon" "$INSTDIR\kinochest.exe,0"
 WriteRegStr HKLM "${REG}" "UninstallString" '"$INSTDIR\Uninstall KinoChest.exe"'
 WriteRegStr HKLM "${REG}" "QuietUninstallString" '"$INSTDIR\Uninstall KinoChest.exe" /S'
 WriteRegDWORD HKLM "${REG}" "NoModify" 1
 WriteRegDWORD HKLM "${REG}" "NoRepair" 1
 WriteRegDWORD HKLM "${REG}" "EstimatedSize" $2
 ${If} ${Errors}
   MessageBox MB_ICONSTOP "Program files installed. Windows could not finish registration. Check permissions and run Setup again." /SD IDOK
   SetErrorLevel 21
   Abort
 ${EndIf}
 DetailPrint "Creating desktop and Start menu shortcuts..."
 Call shortcuts
 StrCpy $canOpen 1
 StrCpy $receipts "Registered in Installed apps. Desktop and Start menu shortcuts created."
 ${If} $action == "update"
   StrCpy $resultTitle "KinoChest updated"
   StrCpy $receipts "KinoChest ${KC_RELEASE} installed$\r$\nSettings and data unchanged."
   ${IfNot} ${FileExists} "$INSTDIR\settings.axn2"
   ${OrIfNot} ${FileExists} "$INSTDIR\data\."
     StrCpy $canOpen 0
     StrCpy $summaryText "KinoChest ${KC_RELEASE} was updated.$\r$\n$\r$\nSettings or a library folder are missing. Run this installer again and choose Repair program and Help."
   ${Else}
     StrCpy $summaryText "KinoChest ${KC_RELEASE} is ready.$\r$\n$\r$\nYour settings and library stayed in place."
   ${EndIf}
 ${ElseIf} $mode == "Repair KinoChest"
 ${OrIf} $eligible == 1
   StrCpy $resultTitle "Repair completed"
   StrCpy $summaryText "KinoChest ${KC_RELEASE} and Help have been checked. Your shortcuts have been restored."
 ${Else}
   StrCpy $resultTitle "KinoChest installed"
   StrCpy $summaryText "KinoChest ${KC_RELEASE} is ready.$\r$\n$\r$\nChoose Add Library from the Library menu to add a folder. The offline guide is under Help."
 ${EndIf}
 finished:
 DetailPrint "$receipts"
SectionEnd
