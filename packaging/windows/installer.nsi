; UDM per-user installer (NSIS 3.x).
;
; Design rules, in order of importance:
;   1. RequestExecutionLevel user   -> the UAC shield never appears.
;   2. Install to $LOCALAPPDATA\Programs\UDM (per user, writable without
;      elevation). Never $PROGRAMFILES, never $PROGRAMDATA.
;   3. Registry writes only under HKCU (uninstall entry, start-menu shortcut
;      metadata). No services, no scheduled tasks, no HKLM.
;   4. Silent, reboot-free, and fully reversible.
;
; Build on Windows:  makensis packaging\windows\installer.nsi
; (expects ..\..\target\x86_64-pc-windows-msvc\release\UDM.exe, UDM-cli.exe and UDM-host.exe,
;  or set QUIET_EXE_DIR / see build.ps1 which stages dist\ first)

Unicode true
!define APPNAME        "UDM"
!ifndef VERSION
!define VERSION        "0.5.3"
!endif
!define PUBLISHER      "Cino"
!define EXE            "UDM.exe"
!define CLIEXE         "UDM-cli.exe"
!define HOSTEXE        "UDM-host.exe"

; Update trust pin: the installer never generates or fetches a pin.
; packaging/windows/build.ps1 reads the single source of truth
; (crates/core/src/updater.rs, PINNED_SPKI_SHA256_HEX - the SPKI
; SHA-256 of the code-signing key) and passes it as /DUDM_SPKI_PIN=... .
; A direct makensis run without that define fails here on purpose; no
; literal pin lives in this file.
!ifndef UDM_SPKI_PIN
!error "UDM_SPKI_PIN is required: build via packaging/windows/build.ps1, which reads it from crates/core/src/updater.rs"
!endif

Name "${APPNAME} ${VERSION}"
OutFile "..\..\dist\UDM-${VERSION}-setup.exe"
InstallDir "$LOCALAPPDATA\Programs\${APPNAME}"
RequestExecutionLevel user          ; <-- no admin, ever
SetCompressor /solid lzma
ShowInstDetails show
ShowUninstDetails show

; Modern UI
!include "MUI2.nsh"
!include "LogicLib.nsh"
!include "nsDialogs.nsh"

; State for the uninstall full-removal opt-in (see un.DataPageCreate).
Var RemoveAllData
Var RemoveAllDataCheckbox
!define MUI_ICON "..\..\crates\gui\assets\icon.ico"
!define MUI_UNICON "..\..\crates\gui\assets\icon.ico"
!define MUI_ABORTWARNING
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
UninstPage custom un.DataPageCreate un.DataPageLeave
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

VIProductVersion "${VERSION}.0"
VIAddVersionKey "ProductName" "${APPNAME}"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "FileDescription" "${APPNAME} installer (per-user, no admin)"
VIAddVersionKey "LegalCopyright" "Copyright (c) 2026 Cino - MIT OR Apache-2.0"

Function un.DataPageCreate
    nsDialogs::Create 1018
    Pop $0
    ${If} $0 == error
        Abort
    ${EndIf}
    ${NSD_CreateLabel} 0 0 100% 24u "UDM normally keeps your data (downloads, database, settings) when you uninstall, in case you reinstall. You can remove all of it now."
    ${NSD_CreateCheckbox} 0 28u 100% 12u "Remove all UDM data from this computer"
    Pop $RemoveAllDataCheckbox
    ${NSD_SetState} $RemoveAllDataCheckbox ${BST_UNCHECKED}
    nsDialogs::Show
FunctionEnd

Function un.DataPageLeave
    ${NSD_GetState} $RemoveAllDataCheckbox $RemoveAllData
FunctionEnd

Section "UDM" SecMain
    SectionIn RO
    SetOutPath "$INSTDIR"

    ; A setup overwrite must land in installed mode: strip any portable
    ; markers sitting in the install dir. A portable copy overwritten
    ; by setup keeps its marker otherwise, and the app would go on
    ; treating the install as portable. (Heal v2 covers the case where
    ; a registry uninstall entry points here; this covers the plain
    ; overwrite path.)
    Delete "$INSTDIR\udm.portable"
    Delete "$INSTDIR\UDM.portable"
    Delete "$INSTDIR\quget.portable"

    ; If an older copy is running, ask politely instead of failing midway.
    File /oname=${EXE}        "..\..\dist\${EXE}"
    File /oname=${CLIEXE}     "..\..\dist\${CLIEXE}"
    File /oname=${HOSTEXE}    "..\..\dist\${HOSTEXE}"
    File /oname=LICENSE.txt   "..\..\LICENSE"
    File /oname=PRIVACY.md    "..\..\docs\PRIVACY.md"
    File /oname=CINO-UI-LICENSE.txt "..\..\crates\gui\vendor\cino-ui\LICENSE"
    File /oname=BE-VIETNAM-PRO-OFL.txt "..\..\crates\gui\vendor\cino-ui\ui\fonts\OFL.txt"

    File /oname=FLUENT-ICONS-LICENSE.txt "..\..\crates\gui\assets\glyphs\sources\LICENSE-Fluent.txt"
    File /oname=BROWSER-MARKS-NOTICE.txt "..\..\crates\gui\assets\glyphs\sources\BROWSER-MARKS-NOTICE.txt"

    ; Browser extension bundles (Settings > Browser points here): one
    ; self-contained folder per browser, staged by build.ps1 into dist.
    SetOutPath "$INSTDIR\extension\chrome"
    File /r "..\..\dist\extension\chrome\*.*"
    SetOutPath "$INSTDIR\extension\firefox"
    File /r "..\..\dist\extension\firefox\*.*"
    ; Firefox installs a file, not a folder: the bundled extension zip
    ; (the Firefox guide in Settings > Browser points at it).
    SetOutPath "$INSTDIR\extension"
    File "..\..\dist\extension\udm-extension-firefox-${VERSION}.zip"
    SetOutPath "$INSTDIR"

    ; First-trust record: the installer ships the same signing-key pin
    ; the binary was built with, so `UDM-cli update pin` output can be
    ; compared against the installed copy. The pin is public.
    FileOpen $0 "$INSTDIR\update-pin.txt" w
    FileWrite $0 "signing_key_pin_spki_sha256=${UDM_SPKI_PIN}$\r$\n"
    FileClose $0

    ; Per-user start menu + desktop shortcut (user profile, not all users).
    CreateDirectory "$SMPROGRAMS\${APPNAME}"
    CreateShortcut "$SMPROGRAMS\${APPNAME}\${APPNAME}.lnk" "$INSTDIR\${EXE}" "" "$INSTDIR\${EXE}" 0
    CreateShortcut "$SMPROGRAMS\${APPNAME}\Uninstall ${APPNAME}.lnk" "$INSTDIR\uninstall.exe"
    CreateShortcut "$DESKTOP\${APPNAME}.lnk" "$INSTDIR\${EXE}" "" "$INSTDIR\${EXE}" 0

    ; Uninstall entry under HKCU only. Registry value/key names and
    ; shortcut paths are case-insensitive on Windows, so an upgrade over
    ; a lowercase 0.4.0 install reuses the same Uninstall key and shortcut
    ; files (no duplicate entries); lowercase exe files left by an upgrade
    ; are flipped to caps by the app's startup rename.
    WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APPNAME}" \
        "DisplayName" "${APPNAME} ${VERSION}"
    WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APPNAME}" \
        "DisplayVersion" "${VERSION}"
    WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APPNAME}" \
        "Publisher" "${PUBLISHER}"
    WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APPNAME}" \
        "InstallLocation" "$INSTDIR"
    WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APPNAME}" \
        "DisplayIcon" "$INSTDIR\${EXE},0"
    WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APPNAME}" \
        "UninstallString" "$INSTDIR\uninstall.exe"
    WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APPNAME}" \
        "QuietUninstallString" "$INSTDIR\uninstall.exe /S"
    WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APPNAME}" \
        "NoModify" 1
    WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APPNAME}" \
        "NoRepair" 1
    WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APPNAME}" \
        "EstimatedSize" 12000

    WriteUninstaller "$INSTDIR\uninstall.exe"
SectionEnd

Section "Uninstall"
    Delete "$DESKTOP\${APPNAME}.lnk"
    Delete "$SMPROGRAMS\${APPNAME}\${APPNAME}.lnk"
    Delete "$SMPROGRAMS\${APPNAME}\Uninstall ${APPNAME}.lnk"
    RMDir "$SMPROGRAMS\${APPNAME}"

    DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APPNAME}"

    ; Browser handoff sweep (item 5): unregister both browsers through
    ; the installed host while it still exists. That deletes exactly
    ; this build's host key, strips the browser's entries from
    ; <data>\handoff\callers.json (per-user data root, and the portable
    ; data folder when the host runs from one), and removes
    ; udm-host.caller when it names that browser. The two DeleteRegKey
    ; lines are the guarantee behind it: they remove the keys even if
    ; the host binary is missing or its unregister fails. Each key is
    ; the leaf host key itself - never a parent key, never another
    ; product's key. The journal, udm.redb and downloads are user data
    ; and stay behind, like the rest of %LOCALAPPDATA%\UDM.
    IfFileExists "$INSTDIR\${HOSTEXE}" host_exists host_missing
    host_exists:
    ExecWait '"$INSTDIR\${HOSTEXE}" --unregister chrome'
    ExecWait '"$INSTDIR\${HOSTEXE}" --unregister firefox'
    host_missing:
    DeleteRegKey HKCU "Software\Google\Chrome\NativeMessagingHosts\pw.cino.udm.handoff.chrome"
    DeleteRegKey HKCU "Software\Mozilla\NativeMessagingHosts\pw.cino.udm.handoff.firefox"

    ; Opt-in full removal (checkbox on the data page; default
    ; unchecked, and silent uninstalls never see the page, so they
    ; keep data too): the per-user data root, the autostart entry,
    ; and the machine-scope browser host keys. The HKCU host keys
    ; above are swept unconditionally, as before. Portable data
    ; beside the exe is covered by the recursive install-dir
    ; removal at the end of this section - in portable mode the
    ; data root IS the exe dir.
    ${If} $RemoveAllData == 1
        DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "UDM"
        DeleteRegKey HKLM "Software\Google\Chrome\NativeMessagingHosts\pw.cino.udm.handoff.chrome"
        DeleteRegKey HKLM "Software\Mozilla\NativeMessagingHosts\pw.cino.udm.handoff.firefox"
        RMDir /r "$LOCALAPPDATA\${APPNAME}"
    ${EndIf}

    Delete "$INSTDIR\${EXE}"
    Delete "$INSTDIR\${CLIEXE}"
    Delete "$INSTDIR\${HOSTEXE}"
    Delete "$INSTDIR\udm-host.caller"
    Delete "$INSTDIR\LICENSE.txt"
    Delete "$INSTDIR\PRIVACY.md"
    Delete "$INSTDIR\CINO-UI-LICENSE.txt"
    Delete "$INSTDIR\BE-VIETNAM-PRO-OFL.txt"
    RMDir /r "$INSTDIR\extension"
    Delete "$INSTDIR\update-pin.txt"
    Delete "$INSTDIR\uninstall.exe"
    ${If} $RemoveAllData == 1
        RMDir /r "$INSTDIR"
    ${Else}
        RMDir "$INSTDIR"
    ${EndIf}

    ; NOTE: user data (%LOCALAPPDATA%\UDM) is deliberately left behind
    ; unless the user ticked the full-removal checkbox on the data
    ; page. Uninstalling the program must not delete your downloads
    ; or database by accident.
SectionEnd
