; SPDX-FileCopyrightText: 2026 Veydan Project
; SPDX-License-Identifier: AGPL-3.0-only
; Additional terms of the licence (its section 7): NOTICE.md

; The label under the icon on Windows: the Start menu and desktop shortcuts
; are called by the label of the product (products.json "label"), not by its
; productName. The installer of Tauri names them "${PRODUCTNAME}.lnk" and has
; no setting for it, and the productName cannot change: the install folder,
; the registry keys of the install and the entry in "Apps & features" are
; made of it, so an update under another name installs a second copy beside
; the first and leaves the old shortcuts on the old version.
;
; Included by the installer before it defines PRODUCTNAME (bundle > windows >
; nsis > installerHooks of tauri.conf.json), hence the name written here:
; scripts/tests/products.tests.mjs keeps both names equal to the config and
; the four files equal but for them.
;
; A shortcut the installer made is renamed, on a first install and on every
; update (which makes none and so renames what an older version left). The
; shortcut keeps its target and its AppUserModelID: only the file name, the
; text under the icon, changes. A pin on the taskbar is a copy of the
; shortcut kept by Windows and stays as it is.

!define VEYDAN_PRODUCT "Veydan Space"
!define VEYDAN_LABEL "vSpace"

; The main binary of this install, known once its files are in place. Empty
; in a run that installed nothing (cancelled, refused): no shortcut is
; touched then. MAINBINARYNAME is not defined yet where .onGUIEnd is compiled.
Var VeydanExe

; A shortcut under the label that is in the way is removed only when it is
; ours; another program's stays, the rename fails, and the shortcut keeps
; the productName.
!macro VEYDAN_RELABEL DIR
  ${If} ${FileExists} "${DIR}\${VEYDAN_PRODUCT}.lnk"
    ${If} ${FileExists} "${DIR}\${VEYDAN_LABEL}.lnk"
      !insertmacro IsShortcutTarget "${DIR}\${VEYDAN_LABEL}.lnk" "$VeydanExe"
      Pop $0
      ${If} $0 = 1
        Delete "${DIR}\${VEYDAN_LABEL}.lnk"
      ${EndIf}
    ${EndIf}
    Rename "${DIR}\${VEYDAN_PRODUCT}.lnk" "${DIR}\${VEYDAN_LABEL}.lnk"
  ${EndIf}
!macroend

; When the name of the main binary changes, the installer points the
; shortcuts at the new one and deletes the old, but it looks for
; "${PRODUCTNAME}.lnk" alone: the same for a shortcut under the label.
!macro VEYDAN_RETARGET DIR
  ${If} $OldMainBinaryName != ""
  ${AndIf} $OldMainBinaryName != "${MAINBINARYNAME}.exe"
    !insertmacro IsShortcutTarget "${DIR}\${VEYDAN_LABEL}.lnk" "$INSTDIR\$OldMainBinaryName"
    Pop $0
    ${If} $0 = 1
      !insertmacro SetShortcutTarget "${DIR}\${VEYDAN_LABEL}.lnk" "$VeydanExe"
    ${EndIf}
  ${EndIf}
!macroend

; After the files are installed: the Start menu shortcut is made by then,
; and the desktop one too when the installer is passive or silent (an update).
!macro NSIS_HOOK_POSTINSTALL
  StrCpy $VeydanExe "$INSTDIR\${MAINBINARYNAME}.exe"
  !insertmacro VEYDAN_RETARGET "$SMPROGRAMS"
  !insertmacro VEYDAN_RETARGET "$DESKTOP"
  !insertmacro VEYDAN_RELABEL "$SMPROGRAMS"
  !insertmacro VEYDAN_RELABEL "$DESKTOP"
!macroend

; An installer run by hand makes the desktop shortcut on its last page
; ("Create desktop shortcut"), after the hook above: renamed when the window
; closes, which it also does after a cancelled install.
Function .onGUIEnd
  ${If} $VeydanExe != ""
    !insertmacro VEYDAN_RELABEL "$DESKTOP"
  ${EndIf}
FunctionEnd

; The uninstaller removes "${PRODUCTNAME}.lnk" alone. As it does: only a
; shortcut of this install, and never during an update.
!macro VEYDAN_UNLABEL DIR
  !insertmacro IsShortcutTarget "${DIR}\${VEYDAN_LABEL}.lnk" "$INSTDIR\${MAINBINARYNAME}.exe"
  Pop $0
  ${If} $0 = 1
    !insertmacro UnpinShortcut "${DIR}\${VEYDAN_LABEL}.lnk"
    Delete "${DIR}\${VEYDAN_LABEL}.lnk"
  ${EndIf}
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  ${If} $UpdateMode <> 1
    !insertmacro VEYDAN_UNLABEL "$SMPROGRAMS"
    !insertmacro VEYDAN_UNLABEL "$DESKTOP"
  ${EndIf}
!macroend
