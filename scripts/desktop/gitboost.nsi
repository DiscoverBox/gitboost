Unicode True
Name "GitBoost"
OutFile "..\..\packages\GitBoost_${VERSION}_x64-setup.exe"
InstallDir "$LOCALAPPDATA\GitBoost"
RequestExecutionLevel user
Icon "..\..\icons\icon.ico"
SetCompressor /SOLID lzma
!define UNINSTALL "Software\Microsoft\Windows\CurrentVersion\Uninstall\GitBoost"
!define RUN "Software\Microsoft\Windows\CurrentVersion\Run"

Page license
LicenseData "..\..\LICENSE"
Page instfiles
UninstPage uninstConfirm
UninstPage instfiles

Section
  SetOutPath "$INSTDIR"
  File "..\..\native\GitBoost.exe"
  !ifdef PROTECTED_CORE
    File "..\..\native\gitboost_core.dll"
  !else
    Delete "$INSTDIR\gitboost_core.dll"
  !endif
  File "..\..\LICENSE"
  File "..\..\NOTICE"
  SetOutPath "$INSTDIR\bin"
  File /oname=gitboost.exe "..\..\native\gitboost-cli.exe"
  SetOutPath "$INSTDIR\wrapper"
  File /oname=git.exe "..\..\native\gitboost-cli.exe"
  SetOutPath "$INSTDIR"
  WriteUninstaller "$INSTDIR\Uninstall.exe"
  CreateShortcut "$SMPROGRAMS\GitBoost.lnk" "$INSTDIR\GitBoost.exe"
  WriteRegStr HKCU "${UNINSTALL}" "DisplayName" "GitBoost"
  WriteRegStr HKCU "${UNINSTALL}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINSTALL}" "DisplayIcon" "$INSTDIR\GitBoost.exe"
  WriteRegStr HKCU "${UNINSTALL}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
SectionEnd

Section "Uninstall"
  ClearErrors
  ExecWait '"$INSTDIR\GitBoost.exe" --remove-entries' $0
  IfErrors cleanup_failed
  StrCmp $0 0 cleanup_done
  cleanup_failed:
    MessageBox MB_OK "Exit GitBoost and restore Git configuration before uninstalling." /SD IDOK
    SetErrorLevel 3
    Abort
  cleanup_done:
  ; Windows can briefly hold the image after the cleanup process exits.
  StrCpy $1 10
  retry_delete:
    ClearErrors
    Delete "$INSTDIR\GitBoost.exe"
    IfErrors 0 deleted
    Sleep 200
    IntOp $1 $1 - 1
    StrCmp $1 0 0 retry_delete
    MessageBox MB_OK "Exit GitBoost from the tray before uninstalling." /SD IDOK
    SetErrorLevel 4
    Abort
  deleted:
  ; Leave entries belonging to a different copy and both profiles untouched.
  ReadRegStr $0 HKCU "${RUN}" "GitBoost"
  StrCmp $0 '"$INSTDIR\GitBoost.exe" --background' 0 +2
    DeleteRegValue HKCU "${RUN}" "GitBoost"
  ReadRegStr $0 HKCU "${RUN}" "GitBoostIsolated"
  StrCmp $0 '"$INSTDIR\GitBoost.exe" --background --isolated' 0 +2
    DeleteRegValue HKCU "${RUN}" "GitBoostIsolated"
  DeleteRegKey HKCU "${UNINSTALL}"
  Delete "$SMPROGRAMS\GitBoost.lnk"
  Delete "$INSTDIR\wrapper\git.exe"
  Delete "$INSTDIR\bin\gitboost.exe"
  RMDir "$INSTDIR\wrapper"
  RMDir "$INSTDIR\bin"
  Delete "$INSTDIR\gitboost_core.dll"
  Delete "$INSTDIR\LICENSE"
  Delete "$INSTDIR\NOTICE"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"
SectionEnd
