Unicode true
RequestExecutionLevel user
SetCompressor /SOLID lzma
SetCompressorDictSize 16
Name "ZSDesk ${VERSION}"
OutFile "${OUTPUT}"
Icon "..\..\crates\zsdesk-app\resources\zsdesk.ico"
InstallDir "$LOCALAPPDATA\Programs\ZSDesk"
ShowInstDetails nevershow
!include "MUI2.nsh"
!include "x64.nsh"
!include "WinVer.nsh"
!include "FileFunc.nsh"
!include "LogicLib.nsh"
!include "nsDialogs.nsh"
!define REGKEY "Software\ZSDesk\Installer\Full"
!define LEGACY "Software\Microsoft\Windows\CurrentVersion\Uninstall\{470DF6E5-CCB7-4A3F-9ED0-F68009D5A91A}_is1"
Var SetupLog
Var LogArg
Var OldDir
Var ResumeFences
Var DesktopIcon
Var MainLogin
Var FenceLogin
Var LoginBits
Var MainChoice
Var FenceChoice
Var DesktopChoice
Var MenuChoice
Var CoreChoice
Var NetworkChoice
Var FencesChoice
Var ThemeChoice
Var CoreCheck
Var NetworkCheck
Var FencesCheck
Var ThemeCheck
Var BoxCheck
!insertmacro MUI_PAGE_DIRECTORY
Page custom OptionsPage SaveOptions
!insertmacro MUI_PAGE_INSTFILES
!define MUI_FINISHPAGE_RUN "$INSTDIR\ZSDesk.exe"
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_LANGUAGE "SimpChinese"
!insertmacro MUI_LANGUAGE "English"
LangString Unsupported ${LANG_SIMPCHINESE} "需要 Windows 10 1809 或更高版本（64 位）。"
LangString Unsupported ${LANG_ENGLISH} "Requires 64-bit Windows 10 version 1809 or later."
LangString Occupied ${LANG_SIMPCHINESE} "请选择空目录。已有旧版安装可使用对应的全量升级安装包。"
LangString Occupied ${LANG_ENGLISH} "Choose an empty directory. For an existing legacy installation, use the full upgrade installer."
LangString Busy ${LANG_SIMPCHINESE} "文件管理器仍在使用，请先完成文件操作。"
LangString Busy ${LANG_ENGLISH} "The file manager is busy. Finish active file operations before continuing."
LangString Failed ${LANG_SIMPCHINESE} "Windows Installer 安装失败，代码 $0。"
LangString Failed ${LANG_ENGLISH} "Windows Installer failed with code $0."
LangString Options ${LANG_SIMPCHINESE} "组件、快捷方式与登录启动"
LangString Options ${LANG_ENGLISH} "Features, shortcuts and sign-in"
LangString DesktopLabel ${LANG_SIMPCHINESE} "创建桌面快捷方式"
LangString DesktopLabel ${LANG_ENGLISH} "Create a desktop shortcut"
LangString MainLabel ${LANG_SIMPCHINESE} "登录 Windows 时打开文件管理器"
LangString MainLabel ${LANG_ENGLISH} "Open the file manager when I sign in"
LangString FencesLabel ${LANG_SIMPCHINESE} "登录 Windows 时启动桌面格子"
LangString FencesLabel ${LANG_ENGLISH} "Start desktop fences when I sign in"
LangString StartupFailed ${LANG_SIMPCHINESE} "程序已安装。登录启动设置未能保存，可在应用设置中调整。"
LangString StartupFailed ${LANG_ENGLISH} "Installed. Sign-in settings could not be saved. You can change them in the application."
LangString CoreLabel ${LANG_SIMPCHINESE} "文件管理、搜索和预览"
LangString CoreLabel ${LANG_ENGLISH} "Files, search and preview"
LangString NetworkLabel ${LANG_SIMPCHINESE} "网络访问"
LangString NetworkLabel ${LANG_ENGLISH} "Network"
LangString FencesModule ${LANG_SIMPCHINESE} "桌面格子"
LangString FencesModule ${LANG_ENGLISH} "Desktop fences"
LangString ThemeLabel ${LANG_SIMPCHINESE} "主题和窗口材质"
LangString ThemeLabel ${LANG_ENGLISH} "Themes and materials"
LangString BoxLabel ${LANG_SIMPCHINESE} "仅使用桌面格子"
LangString BoxLabel ${LANG_ENGLISH} "Desktop fences only"
LangString ModuleNote ${LANG_SIMPCHINESE} "组件共用程序文件，取消勾选不会减小安装体积。"
LangString ModuleNote ${LANG_ENGLISH} "All choices use the same files and disk space."
LangString InvalidModules ${LANG_SIMPCHINESE} "组件清单无效。请检查安装目录中的 zsdesk-modules.ini，原安装将保留。"
LangString InvalidModules ${LANG_ENGLISH} "Invalid zsdesk-modules.ini. Your previous installation is unchanged."
Function .onInit
  SetRegView 64
  ${IfNot} ${RunningX64}
  ${OrIfNot} ${AtLeastBuild} 17763
    MessageBox MB_ICONSTOP|MB_OK "$(Unsupported)" /SD IDOK
    SetErrorLevel 1633
    Abort
  ${EndIf}
  ReadRegStr $OldDir HKCU "${REGKEY}" "Path"
  StrCpy $DesktopChoice 0
  StrCpy $MenuChoice 1
  StrCpy $MainChoice "keep"
  StrCpy $FenceChoice "keep"
  StrCpy $LoginBits 16
  StrCpy $CoreChoice 1
  StrCpy $NetworkChoice 1
  StrCpy $FencesChoice 1
  StrCpy $ThemeChoice 0
  ${If} $OldDir != ""
    GetFullPathName $OldDir "$OldDir\."
    StrCpy $INSTDIR "$OldDir"
    IfFileExists "$OldDir\zsdesk-modules.ini" 0 modulesReady
    ReadINIStr $0 "$OldDir\zsdesk-modules.ini" "Modules" "Version"
    StrCmp $0 "1" 0 invalidModules
    ReadINIStr $CoreChoice "$OldDir\zsdesk-modules.ini" "Modules" "Core"
    ReadINIStr $FencesChoice "$OldDir\zsdesk-modules.ini" "Modules" "Desktop"
    ReadINIStr $NetworkChoice "$OldDir\zsdesk-modules.ini" "Modules" "Network"
    ReadINIStr $ThemeChoice "$OldDir\zsdesk-modules.ini" "Modules" "Theme"
    StrCmp $CoreChoice "1" checkOptions
    StrCmp $CoreChoice "0" 0 invalidModules
    StrCmp $FencesChoice "1" 0 invalidModules
    StrCmp $NetworkChoice "0" 0 invalidModules
    StrCmp $ThemeChoice "0" 0 invalidModules
    checkOptions:
    StrCmp $FencesChoice "0" +2
    StrCmp $FencesChoice "1" 0 invalidModules
    StrCmp $NetworkChoice "0" +2
    StrCmp $NetworkChoice "1" 0 invalidModules
    StrCmp $ThemeChoice "0" +2
    StrCmp $ThemeChoice "1" 0 invalidModules
    Goto modulesReady
    invalidModules:
    MessageBox MB_ICONSTOP|MB_OK "$(InvalidModules)" /SD IDOK
    SetErrorLevel 13
    Abort
    modulesReady:
    ReadRegStr $0 HKCU "${REGKEY}" "DesktopLink"
    ${If} $0 == "1"
      StrCpy $DesktopChoice 1
    ${EndIf}
  ${EndIf}
  ${GetParameters} $0
  ClearErrors
  ${GetOptions} "$0" "/VERYSILENT" $1
  ${IfNot} ${Errors}
    SetSilent silent
  ${EndIf}
  ClearErrors
  ${GetOptions} "$0" "/DIR=" $1
  ${IfNot} ${Errors}
    StrCpy $INSTDIR "$1"
  ${EndIf}
  ClearErrors
  ${GetOptions} "$0" "/LOG=" $1
  ${IfNot} ${Errors}
    StrCpy $SetupLog "$1"
    StrCpy $LogArg '/L*v "$1"'
  ${EndIf}
  ClearErrors
  ${GetOptions} "$0" "/NOSHORTCUTS" $1
  ${IfNot} ${Errors}
    StrCpy $MenuChoice 0
    StrCpy $DesktopChoice 0
  ${EndIf}
FunctionEnd
Function UpdateModules
  ${NSD_GetState} $BoxCheck $0
  ${If} $0 == 1
    ${NSD_Uncheck} $CoreCheck
    ${NSD_Check} $FencesCheck
    ${NSD_Uncheck} $NetworkCheck
    ${NSD_Uncheck} $ThemeCheck
    ${NSD_Uncheck} $MainLogin
    EnableWindow $NetworkCheck 0
    EnableWindow $FencesCheck 0
    EnableWindow $ThemeCheck 0
    EnableWindow $MainLogin 0
  ${Else}
    ${NSD_Check} $CoreCheck
    EnableWindow $NetworkCheck 1
    EnableWindow $FencesCheck 1
    EnableWindow $ThemeCheck 1
    ${If} $LoginBits >= 16
    ${AndIf} $LoginBits <= 19
      EnableWindow $MainLogin 1
    ${EndIf}
  ${EndIf}
  ${NSD_GetState} $FencesCheck $0
  ${If} $0 == 0
    ${NSD_Uncheck} $FenceLogin
    EnableWindow $FenceLogin 0
  ${ElseIf} $LoginBits >= 16
  ${AndIf} $LoginBits <= 19
    EnableWindow $FenceLogin 1
  ${EndIf}
FunctionEnd
Function OptionsPage
  !insertmacro MUI_HEADER_TEXT "$(Options)" "ZSDesk"
  nsDialogs::Create 1018
  Pop $0
  ${NSD_CreateCheckbox} 0 0u 52% 13u "$(CoreLabel)"
  Pop $CoreCheck
  EnableWindow $CoreCheck 0
  ${NSD_CreateCheckbox} 53% 0u 47% 13u "$(FencesModule)"
  Pop $FencesCheck
  ${NSD_CreateCheckbox} 0 17u 52% 13u "$(NetworkLabel)"
  Pop $NetworkCheck
  ${NSD_CreateCheckbox} 53% 17u 47% 13u "$(ThemeLabel)"
  Pop $ThemeCheck
  ${NSD_CreateCheckbox} 0 34u 100% 13u "$(BoxLabel)"
  Pop $BoxCheck
  ${NSD_CreateLabel} 0 51u 100% 20u "$(ModuleNote)"
  Pop $0
  ${NSD_SetState} $NetworkCheck $NetworkChoice
  ${NSD_SetState} $FencesCheck $FencesChoice
  ${NSD_SetState} $ThemeCheck $ThemeChoice
  ${If} $CoreChoice == 0
    ${NSD_Check} $BoxCheck
  ${EndIf}
  ${If} $OldDir != ""
  ${AndIf} $CoreChoice == 1
    EnableWindow $BoxCheck 0
  ${EndIf}
  ${NSD_OnClick} $BoxCheck UpdateModules
  ${NSD_OnClick} $FencesCheck UpdateModules
  ${NSD_CreateCheckbox} 0 76u 100% 14u "$(DesktopLabel)"
  Pop $DesktopIcon
  ${NSD_CreateCheckbox} 0 94u 100% 14u "$(MainLabel)"
  Pop $MainLogin
  ${NSD_CreateCheckbox} 0 112u 100% 14u "$(FencesLabel)"
  Pop $FenceLogin
  ${If} $DesktopChoice == 1
    ${NSD_Check} $DesktopIcon
  ${EndIf}
  ${If} $OldDir != ""
    ExecWait '"$OldDir\ZSDesk.exe" --installer-startup-status "$OldDir"' $LoginBits
  ${EndIf}
  ${If} $LoginBits < 16
  ${OrIf} $LoginBits > 19
    EnableWindow $MainLogin 0
    EnableWindow $FenceLogin 0
  ${Else}
    IntOp $0 $LoginBits & 1
    ${If} $0 != 0
      ${NSD_Check} $MainLogin
    ${EndIf}
    IntOp $0 $LoginBits & 2
    ${If} $0 != 0
      ${NSD_Check} $FenceLogin
    ${EndIf}
  ${EndIf}
  Call UpdateModules
  nsDialogs::Show
FunctionEnd
Function SaveOptions
  ${NSD_GetState} $CoreCheck $CoreChoice
  ${NSD_GetState} $FencesCheck $FencesChoice
  ${NSD_GetState} $NetworkCheck $NetworkChoice
  ${NSD_GetState} $ThemeCheck $ThemeChoice
  ${NSD_GetState} $DesktopIcon $DesktopChoice
  ${If} $LoginBits >= 16
  ${AndIf} $LoginBits <= 19
    ${NSD_GetState} $MainLogin $0
    StrCpy $MainChoice "off"
    ${If} $0 == 1
      StrCpy $MainChoice "on"
    ${EndIf}
    ${NSD_GetState} $FenceLogin $0
    StrCpy $FenceChoice "off"
    ${If} $0 == 1
      StrCpy $FenceChoice "on"
    ${EndIf}
  ${EndIf}
FunctionEnd
Section
  ${If} $INSTDIR == ""
    Goto occupied
  ${EndIf}
  ${If} $OldDir != ""
  ${AndIf} $OldDir != $INSTDIR
    Goto occupied
  ${EndIf}
  ${If} $OldDir == ""
    IfFileExists "$INSTDIR\." 0 fresh
    StrCpy $2 ""
    FindFirst $1 $2 "$INSTDIR\*"
    ${DoWhile} $2 != ""
      ${If} $2 != "."
      ${AndIf} $2 != ".."
        FindClose $1
        Goto occupied
      ${EndIf}
      FindNext $1 $2
    ${Loop}
    FindClose $1
  ${EndIf}
  fresh:
  InitPluginsDir
  SetOutPath "$PLUGINSDIR\payload"
  File /r "${PAYLOAD}\*"
  File "/oname=ZSDesk.msi" "${MSI}"
  IfFileExists "$INSTDIR\ZSDesk.exe" 0 install
    ExecWait '"$OUTDIR\ZSDesk.exe" --shutdown-for-update "$INSTDIR\ZSDesk.exe" --report-desktop' $0
    ${If} $0 == 10
      StrCpy $ResumeFences 1
    ${ElseIf} $0 != 0
      MessageBox MB_ICONSTOP|MB_OK "$(Busy)" /SD IDOK
      SetErrorLevel 1618
      Abort
    ${EndIf}
  install:
  StrCpy $3 ""
  ReadRegStr $1 HKCU "${REGKEY}" "ProductCode"
  ${If} $1 == "${PRODUCT}"
    StrCpy $3 "REINSTALL=ALL REINSTALLMODE=vamus"
  ${EndIf}
  ExecWait '"$SYSDIR\msiexec.exe" /i "$OUTDIR\ZSDesk.msi" /qn /norestart INSTALLDIR="$INSTDIR" MENUSHORTCUTS=$MenuChoice DESKTOPICON=$DesktopChoice ZSCORE=$CoreChoice ZSDESKTOP=$FencesChoice ZSNETWORK=$NetworkChoice ZSTHEME=$ThemeChoice $3 $LogArg' $0
  ${If} $0 != 0
  ${AndIf} $0 != 3010
    MessageBox MB_ICONSTOP|MB_OK "$(Failed)" /SD IDOK
    SetErrorLevel $0
    Abort
  ${EndIf}
  ${If} $0 == 3010
    SetRebootFlag true
  ${EndIf}
  ${If} $MainChoice != "keep"
  ${OrIf} $FenceChoice != "keep"
    ExecWait '"$INSTDIR\ZSDesk.exe" --installer-startup-apply $MainChoice $FenceChoice' $0
    ${If} $0 != 0
      MessageBox MB_ICONEXCLAMATION|MB_OK "$(StartupFailed)" /SD IDOK
    ${EndIf}
  ${EndIf}
  ${If} $ResumeFences == 1
  ${AndIf} $FencesChoice == 1
  ${AndIfNot} ${RebootFlag}
    Exec '"$INSTDIR\ZSDesk.exe" --desktop --resume'
  ${EndIf}
  Goto done
  occupied:
  ${If} $SetupLog != ""
    FileOpen $4 "$SetupLog" a
    FileWrite $4 "Destination check: previous=[$OldDir] destination=[$INSTDIR] entry=[$2]$\r$\n"
    FileClose $4
  ${EndIf}
  MessageBox MB_ICONSTOP|MB_OK "$(Occupied)" /SD IDOK
  SetErrorLevel 1638
  Abort
  done:
SectionEnd
