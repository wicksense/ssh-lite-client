; Pre-install hook to cleanly remove legacy Electron (v0.3.x) installations
; created by electron-builder before installing the Tauri v2 version.
;
; electron-builder deterministic UUIDv5 for appId "com.wicksense.sshliteclient"
; using namespace 50e065bc-3134-11e6-9bab-38c9862bdaf3:
;   dc639564-657e-5873-821b-75a509d169ec
;
; Tauri v2 uses its own uninstall key ("SSH Lite Client"), so this hook only
; matches legacy Electron v0.3.x installations and will not interfere with
; future Tauri v0.4.x+ in-place upgrades.

!include LogicLib.nsh

!define LEGACY_ELECTRON_UNINSTALL_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\dc639564-657e-5873-821b-75a509d169ec"

!macro _SSH_LITE_UNINSTALL_LEGACY_ENTRY ROOT
  ClearErrors
  ReadRegStr $0 ${ROOT} "${LEGACY_ELECTRON_UNINSTALL_KEY}" "QuietUninstallString"
  ${If} $0 != ""
    DetailPrint "Removing previous Electron version of SSH Lite Client..."
    ExecWait '$0'
  ${Else}
    ClearErrors
    ReadRegStr $0 ${ROOT} "${LEGACY_ELECTRON_UNINSTALL_KEY}" "UninstallString"
    ${If} $0 != ""
      DetailPrint "Removing previous Electron version of SSH Lite Client..."
      ExecWait '$0 /S'
    ${EndIf}
  ${EndIf}
!macroend

!macro NSIS_HOOK_PREINSTALL
  Push $0

  ; Check 64-bit registry view (HKCU and HKLM)
  SetRegView 64
  !insertmacro _SSH_LITE_UNINSTALL_LEGACY_ENTRY HKCU
  !insertmacro _SSH_LITE_UNINSTALL_LEGACY_ENTRY HKLM

  ; Check 32-bit registry view as fallback (HKCU and HKLM)
  SetRegView 32
  !insertmacro _SSH_LITE_UNINSTALL_LEGACY_ENTRY HKCU
  !insertmacro _SSH_LITE_UNINSTALL_LEGACY_ENTRY HKLM

  ; Restore default 64-bit view for x64 installer
  SetRegView 64

  Pop $0
!macroend
