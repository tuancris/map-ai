; Map AI Windows installer (NSIS 3, Unicode).
; makensis -DVERSION=x.y.z -DAPP_EXE=path\MapAI.exe -DOUT_FILE=path\MapAI-Setup-x.y.z-x64.exe MapAI.nsi
;
; Interactive: Welcome -> install folder -> install -> finish (launch).
; Silent update from the app: MapAI-Setup.exe /S /UPDATE /D=<folder>
;   waits for the running Map AI to exit, replaces files, starts it again.

Unicode true
SetCompressor /SOLID lzma
RequestExecutionLevel user
ManifestDPIAware true

!include "MUI2.nsh"
!include "FileFunc.nsh"
!include "LogicLib.nsh"
!include "WinVer.nsh"
!include "x64.nsh"

!ifndef VERSION
  !error "Pass -DVERSION=x.y.z"
!endif

!define APP_NAME "Map AI"
!define APP_ID "MapAI"
!define UNINSTALL_EXE "Uninstall Map AI.exe"
!define UNINSTALL_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APP_ID}"

Name "${APP_NAME}"
OutFile "${OUT_FILE}"
InstallDir "$LOCALAPPDATA\Programs\${APP_NAME}"
InstallDirRegKey HKCU "Software\${APP_ID}" "InstallDir"
BrandingText "${APP_NAME} ${VERSION}"
VIProductVersion "${VERSION}.0"
VIAddVersionKey /LANG=0 "ProductName" "${APP_NAME}"
VIAddVersionKey /LANG=0 "FileDescription" "${APP_NAME} Setup"
VIAddVersionKey /LANG=0 "FileVersion" "${VERSION}"
VIAddVersionKey /LANG=0 "ProductVersion" "${VERSION}"
VIAddVersionKey /LANG=0 "CompanyName" "${APP_NAME}"
VIAddVersionKey /LANG=0 "LegalCopyright" "${APP_NAME}"

!define MUI_ICON "MapAI.ico"
!define MUI_UNICON "MapAI.ico"
!define MUI_ABORTWARNING
!define MUI_WELCOMEPAGE_TITLE "Cài đặt ${APP_NAME} ${VERSION}"
!define MUI_WELCOMEPAGE_TEXT "Trình cài đặt sẽ cài ${APP_NAME} lên máy tính của bạn.$\r$\n$\r$\n${APP_NAME} dùng chung một cửa sổ cho Codex, Claude, Cursor và Antigravity. Lịch sử chat và tài khoản được giữ trong thư mục dữ liệu riêng, không bị xóa khi cập nhật.$\r$\n$\r$\nBấm Tiếp để tiếp tục."
!define MUI_DIRECTORYPAGE_TEXT_TOP "Chọn thư mục cài ${APP_NAME}. Thư mục mặc định không cần quyền quản trị.$\r$\nHãy chọn thư mục mà tài khoản Windows của bạn có quyền ghi."
!define MUI_FINISHPAGE_RUN "$INSTDIR\MapAI.exe"
!define MUI_FINISHPAGE_RUN_TEXT "Mở ${APP_NAME}"

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES

!insertmacro MUI_LANGUAGE "Vietnamese"

Var Updating

; Waits until no running Map AI holds MapAI.exe (rename succeeds only then).
!macro WaitForAppExit
  ${If} ${FileExists} "$INSTDIR\MapAI.exe"
    StrCpy $1 0
    ${Do}
      ClearErrors
      Rename "$INSTDIR\MapAI.exe" "$INSTDIR\MapAI.exe.old"
      ${IfNot} ${Errors}
        ${Break}
      ${EndIf}
      IntOp $1 $1 + 1
      ${If} $1 > 60
        ${If} $Updating == "1"
          Delete "$INSTDIR\MapAI.exe.new"
          SetErrorLevel 1
          Abort
        ${EndIf}
        MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "${APP_NAME} đang chạy. Hãy đóng ${APP_NAME} rồi bấm Thử lại." IDRETRY +2
        Abort
        StrCpy $1 0
      ${EndIf}
      Sleep 250
    ${Loop}
  ${EndIf}
!macroend

Function .onInit
  ${IfNot} ${AtLeastWin10}
  ${OrIfNot} ${IsNativeAMD64}
    MessageBox MB_OK|MB_ICONSTOP "${APP_NAME} cần Windows 10 hoặc Windows 11 x64 (Intel/AMD)." /SD IDOK
    SetErrorLevel 1
    Abort
  ${EndIf}
  StrCpy $Updating "0"
  ${GetParameters} $0
  ClearErrors
  ${GetOptions} $0 "/UPDATE" $1
  ${IfNot} ${Errors}
    StrCpy $Updating "1"
  ${EndIf}
FunctionEnd

Section "Map AI" SecMain
  SectionIn RO
  ClearErrors
  SetOutPath "$INSTDIR"
  IfErrors install_failed
  ; Stage the complete payload before moving the previous executable.
  ClearErrors
  File "/oname=MapAI.exe.new" "${APP_EXE}"
  IfErrors install_failed
  ${IfNot} ${FileExists} "$INSTDIR\MapAI.exe"
  ${AndIf} ${FileExists} "$INSTDIR\MapAI.exe.old"
    ClearErrors
    Rename "$INSTDIR\MapAI.exe.old" "$INSTDIR\MapAI.exe"
    IfErrors install_failed
  ${EndIf}
  Delete "$INSTDIR\MapAI.exe.old"
  !insertmacro WaitForAppExit
  ClearErrors
  Rename "$INSTDIR\MapAI.exe.new" "$INSTDIR\MapAI.exe"
  IfErrors restore_old
  ClearErrors
  WriteUninstaller "$INSTDIR\${UNINSTALL_EXE}"
  IfErrors uninstaller_failed
  Delete "$INSTDIR\MapAI.exe.old"
  Goto installed

  uninstaller_failed:
    Delete "$INSTDIR\MapAI.exe"
  restore_old:
    ${If} ${FileExists} "$INSTDIR\MapAI.exe.old"
      Rename "$INSTDIR\MapAI.exe.old" "$INSTDIR\MapAI.exe"
    ${EndIf}
  install_failed:
    Delete "$INSTDIR\MapAI.exe.new"
    MessageBox MB_OK|MB_ICONSTOP "Không cài được ${APP_NAME}. Kiểm tra dung lượng và quyền ghi của thư mục cài." /SD IDOK
    SetErrorLevel 1
    Abort
  installed:

  CreateShortcut "$SMPROGRAMS\${APP_NAME}.lnk" "$INSTDIR\MapAI.exe" "" "$INSTDIR\MapAI.exe" 0
  ${If} $Updating != "1"
    CreateShortcut "$DESKTOP\${APP_NAME}.lnk" "$INSTDIR\MapAI.exe" "" "$INSTDIR\MapAI.exe" 0
  ${EndIf}

  WriteRegStr HKCU "Software\${APP_ID}" "InstallDir" "$INSTDIR"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayName" "${APP_NAME}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "Publisher" "${APP_NAME}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayIcon" "$INSTDIR\MapAI.exe"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "UninstallString" '"$INSTDIR\${UNINSTALL_EXE}"'
  WriteRegStr HKCU "${UNINSTALL_KEY}" "QuietUninstallString" '"$INSTDIR\${UNINSTALL_EXE}" /S'
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoRepair" 1
  ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
  IntFmt $0 "0x%08X" $0
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "EstimatedSize" "$0"

  ${If} $Updating == "1"
    Exec '"$INSTDIR\MapAI.exe"'
  ${EndIf}
SectionEnd

Section "Uninstall"
  !insertmacro WaitForAppExit
  Delete "$INSTDIR\MapAI.exe"
  Delete "$INSTDIR\MapAI.exe.old"
  Delete "$INSTDIR\MapAI.exe.new"
  Delete "$INSTDIR\${UNINSTALL_EXE}"
  RMDir "$INSTDIR"
  Delete "$SMPROGRAMS\${APP_NAME}.lnk"
  Delete "$DESKTOP\${APP_NAME}.lnk"
  DeleteRegKey HKCU "${UNINSTALL_KEY}"
  DeleteRegKey HKCU "Software\${APP_ID}"
  ; Chat history and accounts in %APPDATA%\Mach are kept on purpose.
SectionEnd
