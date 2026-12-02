; Stop only the current user's daemon before replacing or removing its executable.
; Application data is intentionally preserved unless NSIS receives /DELETEAPPDATA.
!macro NSIS_HOOK_PREINSTALL
  IfFileExists "$INSTDIR\forjad.exe" 0 +2
  ExecWait '"$INSTDIR\forjad.exe" stop' $0
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  IfFileExists "$INSTDIR\forjad.exe" 0 +2
  ExecWait '"$INSTDIR\forjad.exe" stop' $0
!macroend
