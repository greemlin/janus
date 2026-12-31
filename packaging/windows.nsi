; Per-user installer: no administrator rights needed.
Unicode true
!include MUI2.nsh
Name "Janus"
VIProductVersion "${VERSION}.0"
VIAddVersionKey "ProductName" "Janus"
VIAddVersionKey "FileDescription" "Janus file sync installer"
VIAddVersionKey "CompanyName" "greemlin"
VIAddVersionKey "LegalCopyright" "greemlin, MIT license"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "ProductVersion" "${VERSION}"
OutFile "../target/release-assets/Janus-Setup-windows-x64.exe"
InstallDir "$LOCALAPPDATA\Programs\Janus"
RequestExecutionLevel user
SetCompressor /SOLID lzma
!define MUI_ICON "../dist/icon.ico"
!define MUI_UNICON "../dist/icon.ico"
!define MUI_FINISHPAGE_RUN "$INSTDIR\janus.exe"
!insertmacro MUI_PAGE_LICENSE "../LICENSE"
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"
!define UN "Software\Microsoft\Windows\CurrentVersion\Uninstall\Janus"
Section
  SetOutPath $INSTDIR
  File /oname=janus.exe "../target/release-assets/janus-windows-x64.exe"
  WriteUninstaller "$INSTDIR\uninstall.exe"
  CreateShortcut "$SMPROGRAMS\Janus.lnk" "$INSTDIR\janus.exe"
  CreateShortcut "$DESKTOP\Janus.lnk" "$INSTDIR\janus.exe"
  WriteRegStr HKCU "${UN}" DisplayName "Janus"
  WriteRegStr HKCU "${UN}" DisplayVersion "${VERSION}"
  WriteRegStr HKCU "${UN}" DisplayIcon "$INSTDIR\janus.exe"
  WriteRegStr HKCU "${UN}" UninstallString '"$INSTDIR\uninstall.exe"'
SectionEnd
Section Uninstall
  Delete "$INSTDIR\janus.exe"
  Delete "$INSTDIR\janus.old.exe"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"
  Delete "$SMPROGRAMS\Janus.lnk"
  Delete "$DESKTOP\Janus.lnk"
  DeleteRegKey HKCU "${UN}"
SectionEnd
