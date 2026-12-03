; Per-user installer (no administrator needed). Build with:
;   makensis /DVERSION=x.y.z packaging\windows.nsi
Unicode true
!include "MUI2.nsh"

!define APP "Project Hangar"
!define UNINSTALL_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\ProjectHangar"

Name "${APP}"
OutFile "..\dist\Project-Hangar-${VERSION}-Windows-setup.exe"
InstallDir "$LOCALAPPDATA\Programs\${APP}"
RequestExecutionLevel user
SetCompressor /SOLID lzma
!define MUI_ICON "..\assets\AppIcon.ico"
!define MUI_UNICON "..\assets\AppIcon.ico"
!define MUI_FINISHPAGE_RUN "$INSTDIR\project-hangar.exe"

!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

Section
  SetOutPath "$INSTDIR"
  File /oname=project-hangar.exe "..\target\release\devpanel.exe"
  File "..\assets\AppIcon.ico"
  File "..\LICENSE"
  WriteUninstaller "$INSTDIR\uninstall.exe"
  CreateShortcut "$SMPROGRAMS\${APP}.lnk" "$INSTDIR\project-hangar.exe" "" "$INSTDIR\AppIcon.ico"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayName" "${APP}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayIcon" "$INSTDIR\AppIcon.ico"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
SectionEnd

; The workspace in %APPDATA% is the user's: it stays.
Section "Uninstall"
  Delete "$INSTDIR\project-hangar.exe"
  Delete "$INSTDIR\AppIcon.ico"
  Delete "$INSTDIR\LICENSE"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"
  Delete "$SMPROGRAMS\${APP}.lnk"
  DeleteRegKey HKCU "${UNINSTALL_KEY}"
SectionEnd
