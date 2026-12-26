Unicode True
Name "GitBoost Iced (prototype)"
OutFile "..\..\packages\GitBoost-Iced-windows-x64-setup.exe"
InstallDir "$LOCALAPPDATA\Programs\GitBoost Iced"
RequestExecutionLevel user
Icon "..\..\src-tauri\icons\icon.ico"
SetCompressor /SOLID lzma
!define UNINSTALL "Software\Microsoft\Windows\CurrentVersion\Uninstall\GitBoostIced"
!define RUN "Software\Microsoft\Windows\CurrentVersion\Run"

Page license
LicenseData "..\..\LICENSE"
Page instfiles
UninstPage uninstConfirm
UninstPage instfiles

Section
  SetOutPath "$INSTDIR"
  File "..\..\native\gitboost-iced.exe"
  File "..\..\LICENSE"
  WriteUninstaller "$INSTDIR\Uninstall.exe"
  CreateShortcut "$SMPROGRAMS\GitBoost Iced.lnk" "$INSTDIR\gitboost-iced.exe"
  WriteRegStr HKCU "${UNINSTALL}" "DisplayName" "GitBoost Iced (prototype)"
  WriteRegStr HKCU "${UNINSTALL}" "DisplayIcon" "$INSTDIR\gitboost-iced.exe"
  WriteRegStr HKCU "${UNINSTALL}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
SectionEnd

Section "Uninstall"
  ClearErrors
  Delete "$INSTDIR\gitboost-iced.exe"
  IfErrors 0 +3
    MessageBox MB_OK "Exit GitBoost Iced from the tray before uninstalling." /SD IDOK
    Abort
  ; Leave entries belonging to a different copy and both profiles untouched.
  ReadRegStr $0 HKCU "${RUN}" "GitBoostIced"
  StrCmp $0 '"$INSTDIR\gitboost-iced.exe" --background' 0 +2
    DeleteRegValue HKCU "${RUN}" "GitBoostIced"
  ReadRegStr $0 HKCU "${RUN}" "GitBoostIcedSystem"
  StrCmp $0 '"$INSTDIR\gitboost-iced.exe" --background --system-git' 0 +2
    DeleteRegValue HKCU "${RUN}" "GitBoostIcedSystem"
  DeleteRegKey HKCU "${UNINSTALL}"
  Delete "$SMPROGRAMS\GitBoost Iced.lnk"
  Delete "$INSTDIR\LICENSE"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"
SectionEnd
