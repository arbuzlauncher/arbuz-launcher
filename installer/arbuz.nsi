Unicode true
SetCompressor /SOLID lzma
ManifestDPIAware true

!include "MUI2.nsh"
!include "LogicLib.nsh"
!include "FileFunc.nsh"
!include "nsDialogs.nsh"

!ifndef ROOT
  !define ROOT ".."
!endif
!ifndef APP_VERSION
  !define APP_VERSION "1.0.0"
!endif
!ifndef APP_VER4
  !define APP_VER4 "1.0.0.0"
!endif

!define APP_NAME "Arbuz Launcher"
!define APP_EXE "arbuz-launcher.exe"
!define APP_PUBLISHER "Arbuz"
!define APP_KEY "Software\${APP_PUBLISHER}\${APP_NAME}"
!define UNINST_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APP_NAME}"

; ---------------------------------------------------------------------------
; Установщик не просит права администратора при запуске. Режим установки
; выбирается в конце мастера: «для всех» перезапускает установщик через UAC
; (ExecShell runas), «для одного» ставится сразу без повышения прав.
; ---------------------------------------------------------------------------
RequestExecutionLevel user

Name "${APP_NAME}"
OutFile "${ROOT}\src-tauri\target\release\bundle\arbuz\Arbuz-Launcher-${APP_VERSION}-setup.exe"
InstallDir "$PROFILE\arbuz-launcher"
ShowInstDetails show
ShowUninstDetails show

VIProductVersion "${APP_VER4}"
VIAddVersionKey /LANG=1033 "ProductName" "${APP_NAME}"
VIAddVersionKey /LANG=1033 "FileDescription" "${APP_NAME} Setup"
VIAddVersionKey /LANG=1033 "FileVersion" "${APP_VERSION}"
VIAddVersionKey /LANG=1033 "ProductVersion" "${APP_VERSION}"
VIAddVersionKey /LANG=1033 "CompanyName" "${APP_PUBLISHER}"
VIAddVersionKey /LANG=1033 "LegalCopyright" "${APP_PUBLISHER}"

!define MUI_ICON "icon.ico"
!define MUI_UNICON "icon.ico"
!define MUI_BGCOLOR "11140F"
!define MUI_TEXTCOLOR "E1E4DA"
!define MUI_INSTFILESPAGE_COLORS "E1E4DA 11140F"
!define MUI_INSTFILESPAGE_PROGRESSBAR "colored"
!define MUI_ABORTWARNING
!define MUI_LANGDLL_REGISTRY_ROOT "HKCU"
!define MUI_LANGDLL_REGISTRY_KEY "${APP_KEY}"
!define MUI_LANGDLL_REGISTRY_VALUENAME "Language"

!define MUI_PAGE_CUSTOMFUNCTION_PRE SkipIfElevated
!insertmacro MUI_PAGE_WELCOME
!define MUI_PAGE_CUSTOMFUNCTION_PRE SkipIfElevated
!insertmacro MUI_PAGE_DIRECTORY
Page custom ShortcutsPageCreate ShortcutsPageLeave
Page custom ModePageCreate ModePageLeave
Page custom PreviousDataPageCreate PreviousDataPageLeave
!insertmacro MUI_PAGE_INSTFILES
!define MUI_FINISHPAGE_RUN
!define MUI_FINISHPAGE_RUN_TEXT "$(RunApp)"
!define MUI_FINISHPAGE_RUN_FUNCTION RunLauncher
!define MUI_PAGE_CUSTOMFUNCTION_SHOW FinishPageShow
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES

!insertmacro MUI_LANGUAGE "English"
!insertmacro MUI_LANGUAGE "Russian"
!insertmacro MUI_LANGUAGE "Polish"
!insertmacro MUI_LANGUAGE "Ukrainian"
!insertmacro MUI_LANGUAGE "Belarusian"
!insertmacro MUI_LANGUAGE "Serbian"
!insertmacro MUI_LANGUAGE "Slovak"
!insertmacro MUI_LANGUAGE "Esperanto"
!insertmacro MUI_LANGUAGE "Estonian"
!insertmacro MUI_LANGUAGE "Finnish"
!insertmacro MUI_LANGUAGE "French"
!insertmacro MUI_LANGUAGE "German"
!insertmacro MUI_LANGUAGE "Latvian"
!insertmacro MUI_LANGUAGE "Lithuanian"
!insertmacro MUI_LANGUAGE "SimpChinese"
!insertmacro MUI_LANGUAGE "Japanese"
!insertmacro MUI_LANGUAGE "Uzbek"
!insertmacro MUI_LANGUAGE "Georgian"
!insertmacro MUI_LANGUAGE "Kazakh"
!insertmacro MUI_LANGUAGE "Kyrgyz"
!insertmacro MUI_LANGUAGE "Tajik"
!insertmacro MUI_LANGUAGE "Inuktitut"
!insertmacro MUI_LANGUAGE "Farsi"
!insertmacro MUI_LANGUAGE "Arabic"
!insertmacro MUI_LANGUAGE "Hebrew"
!insertmacro MUI_LANGUAGE "Armenian"
!insertmacro MUI_LANGUAGE "Portuguese"
!insertmacro MUI_LANGUAGE "Azerbaijani"
!insertmacro MUI_LANGUAGE "Olbanian"
!insertmacro MUI_RESERVEFILE_LANGDLL

!include "lang\custom.nsh"
!include "lang\strings.nsh"

LangString RunApp ${LANG_ENGLISH} "Run ${APP_NAME}"
LangString RunApp ${LANG_RUSSIAN} "Запустить ${APP_NAME}"
LangString Desktop ${LANG_ENGLISH} "Create desktop shortcut"
LangString Desktop ${LANG_RUSSIAN} "Создать ярлык на рабочем столе"
LangString StartMenuShortcut ${LANG_ENGLISH} "Create a Start Menu shortcut"
LangString StartMenuShortcut ${LANG_RUSSIAN} "Создать ярлык в меню «Пуск»"
LangString ShortcutsTitle ${LANG_ENGLISH} "Shortcuts"
LangString ShortcutsTitle ${LANG_RUSSIAN} "Ярлыки"
LangString ShortcutsSubtitle ${LANG_ENGLISH} "Choose which shortcuts to create."
LangString ShortcutsSubtitle ${LANG_RUSSIAN} "Выберите, какие ярлыки создать."
LangString Busy ${LANG_ENGLISH} "The launcher is running. Close it and try again."
LangString Busy ${LANG_RUSSIAN} "Лаунчер запущен. Закройте его и повторите."
LangString AlreadyInstalled ${LANG_ENGLISH} "${APP_NAME} is already installed:$\r$\n$ExistingDir$\r$\n$\r$\nYes — reinstall and keep settings.$\r$\nNo — uninstall.$\r$\nCancel — exit."
LangString AlreadyInstalled ${LANG_RUSSIAN} "${APP_NAME} уже установлен:$\r$\n$ExistingDir$\r$\n$\r$\nДа — переустановить, настройки сохранятся.$\r$\nНет — удалить.$\r$\nОтмена — выйти."
LangString NeedAdmin ${LANG_ENGLISH} "This version was installed for all users. Run the installer as administrator to remove it."
LangString NeedAdmin ${LANG_RUSSIAN} "Эта версия установлена для всех пользователей. Запустите установщик от имени администратора, чтобы удалить её."
LangString NeedAdminInstall ${LANG_ENGLISH} "Administrator rights are required to install for all users."
LangString NeedAdminInstall ${LANG_RUSSIAN} "Для установки для всех пользователей нужны права администратора."
LangString PreviousTitle ${LANG_ENGLISH} "Existing launcher data"
LangString PreviousTitle ${LANG_RUSSIAN} "Данные прежней установки"
LangString PreviousHint ${LANG_ENGLISH} "Moving Arbuz? Select the former data folder containing config.json or instances. Leave this blank to keep the default or the current selection on repair."
LangString PreviousHint ${LANG_RUSSIAN} "Переносите Arbuz? Выберите прежнюю папку данных с config.json или instances. Пустое поле оставит папку по умолчанию или прежний выбор при ремонте."
LangString PreviousBrowse ${LANG_ENGLISH} "Browse…"
LangString PreviousBrowse ${LANG_RUSSIAN} "Обзор…"
LangString PreviousMissing ${LANG_ENGLISH} "That folder does not look like the preserved Arbuz data folder. Choose the folder shown in Settings before uninstalling."
LangString PreviousMissing ${LANG_RUSSIAN} "Не найдены сохранённые данные Arbuz. Укажите папку, которая была показана в настройках до удаления."


; Режим установки: по умолчанию — для одного пользователя (рекомендуется).
LangString MULTIUSER_TEXT_INSTALLMODE_TITLE ${LANG_ENGLISH} "Installation mode"
LangString MULTIUSER_TEXT_INSTALLMODE_TITLE ${LANG_RUSSIAN} "Режим установки"
LangString MULTIUSER_TEXT_INSTALLMODE_SUBTITLE ${LANG_ENGLISH} "Choose how to install ${APP_NAME}: for all users or for a single user."
LangString MULTIUSER_TEXT_INSTALLMODE_SUBTITLE ${LANG_RUSSIAN} "Выберите, как установить ${APP_NAME}: для всех пользователей или для одного."
LangString MULTIUSER_INNERTEXT_INSTALLMODE_TOP ${LANG_ENGLISH} "Select the installation mode:"
LangString MULTIUSER_INNERTEXT_INSTALLMODE_TOP ${LANG_RUSSIAN} "Выберите режим установки:"
LangString MULTIUSER_INNERTEXT_INSTALLMODE_ALLUSERS ${LANG_ENGLISH} "Install for all users (administrator rights)"
LangString MULTIUSER_INNERTEXT_INSTALLMODE_ALLUSERS ${LANG_RUSSIAN} "Установить для всех пользователей (права администратора)"
LangString MULTIUSER_INNERTEXT_INSTALLMODE_CURRENTUSER ${LANG_ENGLISH} "Install for a single user (recommended)"
LangString MULTIUSER_INNERTEXT_INSTALLMODE_CURRENTUSER ${LANG_RUSSIAN} "Установить для одного пользователя (рекомендуется)"

; Для олбанского — короткий английский вариант вместо пустого окна.
!macro INSTALLER_FALLBACKS LANGID
  LangString AlreadyInstalled ${LANGID} "${APP_NAME} is already installed in $ExistingDir. Yes — reinstall, No — uninstall, Cancel — exit."
  LangString NeedAdmin ${LANGID} "This version was installed for all users. Run the installer as administrator to remove it."
!macroend
!insertmacro INSTALLER_FALLBACKS ${LANG_OLBANIAN}

Var InstallMode
Var IsAdmin
Var CanRunLauncher
Var Elevated
Var StartMenuChk
Var DesktopChk
Var ExistingUninstall
Var ExistingDir
Var ExistingMode
Var SmCheckbox
Var DtCheckbox
Var ModeRadioAll
Var ModeRadioCur
Var StageDir
Var BackupDir
Var NewSlot
Var SlotDir
Var ActiveFile
Var SetupLock
Var DeferSlot
Var UpdateTicket
Var PreviousSlot
Var PreviousData
Var PreviousField

; Test the actual process token, including when Explorer was used to start
; the installer elevated directly. An unknown token never spawns the app.
!macro DETECT_PROCESS_ELEVATION
  Push $0
  Push $1
  Push $2
  Push $3
  StrCpy $IsAdmin 0
  StrCpy $CanRunLauncher 0
  System::Call 'advapi32::OpenProcessToken(p -1, i 8, *p .r0) i.r1'
  ${If} $1 != 0
    System::Call 'advapi32::GetTokenInformation(p r0, i 20, *i .r1, i 4, *i .r2) i.r3'
    System::Call 'kernel32::CloseHandle(p r0)'
    ${If} $3 != 0
      ${If} $1 != 0
        StrCpy $IsAdmin 1
      ${Else}
        StrCpy $CanRunLauncher 1
      ${EndIf}
    ${EndIf}
  ${EndIf}
  Pop $3
  Pop $2
  Pop $1
  Pop $0
!macroend

Function DetectElevated
  !insertmacro DETECT_PROCESS_ELEVATION
FunctionEnd

Function un.DetectElevated
  !insertmacro DETECT_PROCESS_ELEVATION
FunctionEnd

; Ищет уже установленную копию: сначала общую (HKLM), потом пользовательскую.
Function DetectExisting
  StrCpy $ExistingUninstall ""
  StrCpy $ExistingDir ""
  StrCpy $ExistingMode ""
  ReadRegStr $0 HKLM "${UNINST_KEY}" "UninstallString"
  ReadRegStr $1 HKLM "${UNINST_KEY}" "InstallLocation"
  StrCmp $0 "" check_user
  StrCpy $ExistingUninstall $0
  StrCpy $ExistingDir $1
  StrCpy $ExistingMode "AllUsers"
  Goto done
  check_user:
  ReadRegStr $0 HKCU "${UNINST_KEY}" "UninstallString"
  ReadRegStr $1 HKCU "${UNINST_KEY}" "InstallLocation"
  StrCmp $0 "" done
  StrCpy $ExistingUninstall $0
  StrCpy $ExistingDir $1
  StrCpy $ExistingMode "CurrentUser"
  done:
FunctionEnd

Function SkipIfElevated
  ${If} $Elevated == 1
    Abort
  ${EndIf}
FunctionEnd

Function .onInit
  SetRegView 64
  Call DetectElevated

  StrCpy $InstallMode "CurrentUser"
  StrCpy $Elevated 0
  StrCpy $StartMenuChk 1
  StrCpy $DesktopChk 0
  StrCpy $DeferSlot 0
  StrCpy $PreviousData ""

  ; An in-app update must identify the exact registered per-user install.
  ; It must never fall back to HKLM or create a new install.
  ${GetOptions} $CMDLINE "/update-current-user" $0
  ${IfNot} ${Errors}
    ReadRegStr $0 HKCU "${APP_KEY}" "InstallDir"
    ReadRegStr $1 HKCU "${APP_KEY}" "InstallMode"
    ReadEnvStr $2 "ARBUZ_UPDATE_INSTALL_DIR"
    ${IfNot} ${Silent}
    ${OrIf} $0 == ""
    ${OrIf} $1 != "CurrentUser"
    ${OrIf} $0 != $2
      SetErrorLevel 2
      Quit
    ${EndIf}
    IfFileExists "$0\${APP_EXE}" +3
      SetErrorLevel 2
      Quit
    StrCpy $INSTDIR $0
    ; A quiet update does not recreate shortcuts the user did not ask for.
    StrCpy $StartMenuChk 0
    ${GetOptions} $CMDLINE "/defer-slot-v1" $0
    ${IfNot} ${Errors}
      ReadEnvStr $PreviousSlot "ARBUZ_UPDATE_PREVIOUS"
      ReadEnvStr $UpdateTicket "ARBUZ_UPDATE_TICKET"
      StrLen $0 $UpdateTicket
      StrCmp $0 32 0 invalid_update_request
      StrCmpS $PreviousSlot "a" +2 0
      StrCmpS $PreviousSlot "b" 0 invalid_update_request
      StrCpy $DeferSlot 1
    ${EndIf}
    Return
    invalid_update_request:
      SetErrorLevel 2
      Quit
  ${EndIf}

  ; Optional explicit data path for unattended relocation. Not read by the
  ; deferred updater, which keeps the established program-root binding.
  IfSilent 0 +2
    ReadEnvStr $PreviousData "ARBUZ_SETUP_REUSE_DATA"

  ; Перезапуск с правами администратора: язык, папка и ярлыки приходят
  ; из командной строки, мастер сразу переходит к установке.
  ${GetOptions} $CMDLINE "/elevated" $0
  ${IfNot} ${Errors}
    StrCpy $Elevated 1
  ${EndIf}
  ${GetOptions} $CMDLINE "/allusers" $0
  ${IfNot} ${Errors}
    StrCpy $InstallMode "AllUsers"
  ${EndIf}
  ${GetOptions} $CMDLINE "/nostartmenu" $0
  ${IfNot} ${Errors}
    StrCpy $StartMenuChk 0
  ${EndIf}
  ${GetOptions} $CMDLINE "/nodesktop" $0
  ${IfNot} ${Errors}
    StrCpy $DesktopChk 0
  ${EndIf}
  ${GetOptions} $CMDLINE "/desktop" $0
  ${IfNot} ${Errors}
    StrCpy $DesktopChk 1
  ${EndIf}

  ${If} $Elevated == 1
    ${GetOptions} $CMDLINE "/LANG=" $0
    ${IfNot} ${Errors}
      StrCpy $LANGUAGE $0
    ${EndIf}
    ${If} $IsAdmin != 1
      MessageBox MB_OK|MB_ICONSTOP "$(NeedAdminInstall)"
      Quit
    ${EndIf}
  ${Else}
    !insertmacro MUI_LANGDLL_DISPLAY
  ${EndIf}

  ${If} $Elevated != 1
    Call DetectExisting
    ; Тихая установка всегда обновляет существующую копию, не показывая вопрос.
    IfSilent 0 ask_existing
      ${If} $ExistingMode == "AllUsers"
        StrCpy $InstallMode "AllUsers"
        StrCpy $INSTDIR $ExistingDir
      ${EndIf}
      Goto no_existing
    ask_existing:
    StrCmp $ExistingUninstall "" no_existing

    ; Существующая установка задаёт режим и папку по умолчанию.
    StrCmp $ExistingMode "AllUsers" 0 ask
    StrCpy $InstallMode "AllUsers"
    StrCpy $INSTDIR $ExistingDir

    ask:
    MessageBox MB_YESNOCANCEL|MB_ICONQUESTION "$(AlreadyInstalled)" IDYES reinstall IDNO uninstall
    Quit

    uninstall:
      ExecWait '$ExistingUninstall'
      Quit

    reinstall:
    no_existing:

    ; Каталог по умолчанию: Program Files для «всех», профиль — для одного.
    ; Если /D= уже задал другую папку, не перезаписываем её.
    ${If} $INSTDIR == "$PROFILE\arbuz-launcher"
      ${If} $InstallMode == "AllUsers"
        ReadRegStr $0 HKLM "${APP_KEY}" "InstallDir"
        ${If} $0 == ""
          StrCpy $INSTDIR "$PROGRAMFILES64\Arbuz Launcher"
        ${Else}
          StrCpy $INSTDIR $0
        ${EndIf}
      ${Else}
        ReadRegStr $0 HKCU "${APP_KEY}" "InstallDir"
        ${If} $0 == ""
          StrCpy $INSTDIR "$PROFILE\arbuz-launcher"
        ${Else}
          StrCpy $INSTDIR $0
        ${EndIf}
      ${EndIf}
    ${EndIf}
  ${EndIf}
FunctionEnd

Function un.onInit
  SetRegView 64
  Call un.DetectElevated
  !insertmacro MUI_UNGETLANGUAGE

  ; NSIS initializes $INSTDIR to the directory of the invoked uninstaller.
  ; Compare that directory to registrations; never assign another install's
  ; directory from registry data. This supports an old install with no marker.
  ReadRegStr $0 HKCU "${APP_KEY}" "InstallDir"
  ReadRegStr $1 HKLM "${APP_KEY}" "InstallDir"
  ${If} $INSTDIR == $0
  ${AndIf} $INSTDIR != $1
    StrCpy $InstallMode "CurrentUser"
  ${ElseIf} $INSTDIR == $1
  ${AndIf} $INSTDIR != $0
    StrCpy $InstallMode "AllUsers"
  ${Else}
    MessageBox MB_OK|MB_ICONSTOP "This folder does not identify a unique Arbuz Launcher installation." /SD IDOK
    SetErrorLevel 2
    Quit
  ${EndIf}

  ${If} $InstallMode == "AllUsers"
    ${If} $IsAdmin != 1
      IfSilent refused_uninstall
      ClearErrors
      ExecShell "runas" "$INSTDIR\uninstall.exe" ""
      IfErrors refused_uninstall
      Quit
      refused_uninstall:
      MessageBox MB_OK|MB_ICONSTOP "$(NeedAdmin)" /SD IDOK
      SetErrorLevel 2
      Quit
    ${EndIf}
    SetShellVarContext all
  ${Else}
    SetShellVarContext current
  ${EndIf}
FunctionEnd

Function ShortcutsPageCreate
  ${If} $Elevated == 1
    Abort
  ${EndIf}
  !insertmacro MUI_HEADER_TEXT "$(ShortcutsTitle)" "$(ShortcutsSubtitle)"
  nsDialogs::Create 1018
  Pop $0
  ${If} $0 == error
    Abort
  ${EndIf}

  ${NSD_CreateCheckbox} 0 0 100% 12u "$(StartMenuShortcut)"
  Pop $SmCheckbox
  ${If} $StartMenuChk == 1
    ${NSD_SetState} $SmCheckbox ${BST_CHECKED}
  ${EndIf}

  ${NSD_CreateCheckbox} 0 20u 100% 12u "$(Desktop)"
  Pop $DtCheckbox
  ${If} $DesktopChk == 1
    ${NSD_SetState} $DtCheckbox ${BST_CHECKED}
  ${EndIf}

  nsDialogs::Show
FunctionEnd

Function ShortcutsPageLeave
  ${NSD_GetState} $SmCheckbox $0
  ${If} $0 == ${BST_CHECKED}
    StrCpy $StartMenuChk 1
  ${Else}
    StrCpy $StartMenuChk 0
  ${EndIf}
  ${NSD_GetState} $DtCheckbox $0
  ${If} $0 == ${BST_CHECKED}
    StrCpy $DesktopChk 1
  ${Else}
    StrCpy $DesktopChk 0
  ${EndIf}
FunctionEnd

Function ModePageCreate
  ${If} $Elevated == 1
    Abort
  ${EndIf}
  !insertmacro MUI_HEADER_TEXT "$(MULTIUSER_TEXT_INSTALLMODE_TITLE)" "$(MULTIUSER_TEXT_INSTALLMODE_SUBTITLE)"
  nsDialogs::Create 1018
  Pop $0
  ${If} $0 == error
    Abort
  ${EndIf}

  ${NSD_CreateLabel} 0 0 100% 40u "$(MULTIUSER_INNERTEXT_INSTALLMODE_TOP)"
  Pop $0
  ${NSD_CreateRadioButton} 15u 50u -15u 12u "$(MULTIUSER_INNERTEXT_INSTALLMODE_ALLUSERS)"
  Pop $ModeRadioAll
  ${NSD_CreateRadioButton} 15u 72u -15u 12u "$(MULTIUSER_INNERTEXT_INSTALLMODE_CURRENTUSER)"
  Pop $ModeRadioCur
  ${If} $InstallMode == "AllUsers"
    ${NSD_SetState} $ModeRadioAll ${BST_CHECKED}
  ${Else}
    ${NSD_SetState} $ModeRadioCur ${BST_CHECKED}
  ${EndIf}

  nsDialogs::Show
FunctionEnd

Function ModePageLeave
  ${NSD_GetState} $ModeRadioAll $0
  ${If} $0 == ${BST_CHECKED}
    StrCpy $InstallMode "AllUsers"
    ; Папку не меняли — для общей установки берём Program Files.
    ${If} $INSTDIR == "$PROFILE\arbuz-launcher"
      StrCpy $INSTDIR "$PROGRAMFILES64\Arbuz Launcher"
    ${EndIf}
    ${If} $IsAdmin != 1
      StrCpy $1 ""
      ${If} $StartMenuChk != 1
        StrCpy $1 "$1 /nostartmenu"
      ${EndIf}
      ${If} $DesktopChk == 1
        StrCpy $1 "$1 /desktop"
      ${Else}
        StrCpy $1 "$1 /nodesktop"
      ${EndIf}
      ClearErrors
      ExecShell "runas" "$EXEPATH" "/allusers /elevated /LANG=$LANGUAGE$1 /D=$INSTDIR"
      ${If} ${Errors}
        MessageBox MB_OK|MB_ICONSTOP "$(NeedAdminInstall)"
        Abort
      ${EndIf}
      Quit
    ${EndIf}
  ${Else}
    StrCpy $InstallMode "CurrentUser"
  ${EndIf}
FunctionEnd

Function PreviousDataPageCreate
  ${If} $InstallMode != "CurrentUser"
    Abort
  ${EndIf}
  !insertmacro MUI_HEADER_TEXT "$(PreviousTitle)" ""
  nsDialogs::Create 1018
  Pop $0
  StrCmp $0 error 0 +2
    Abort
  ${NSD_CreateLabel} 0 0 100% 44u "$(PreviousHint)"
  Pop $0
  ${NSD_CreateText} 0 51u 76% 14u "$PreviousData"
  Pop $PreviousField
  ${NSD_CreateButton} 78% 51u 22% 14u "$(PreviousBrowse)"
  Pop $0
  ${NSD_OnClick} $0 PreviousDataBrowse
  nsDialogs::Show
FunctionEnd

Function PreviousDataBrowse
  Pop $0
  nsDialogs::SelectFolderDialog "$(PreviousTitle)" "$PreviousData"
  Pop $0
  StrCmp $0 error +2
    ${NSD_SetText} $PreviousField $0
FunctionEnd

; Set the error flag for an unavailable or unrelated data folder; never copy
; anything into the new program directory or merge items from two profiles.
Function ValidatePreviousData
  ClearErrors
  StrCmp $PreviousData "" previous_data_valid
  GetFullPathName $PreviousData "$PreviousData"
  IfErrors previous_data_missing
  IfFileExists "$PreviousData\config.json" previous_data_valid
  IfFileExists "$PreviousData\accounts.json" previous_data_valid
  IfFileExists "$PreviousData\instances\*.*" previous_data_valid
  previous_data_missing:
    SetErrors
  previous_data_valid:
FunctionEnd

Function PreviousDataPageLeave
  ${NSD_GetText} $PreviousField $PreviousData
  Call ValidatePreviousData
  IfErrors 0 +3
    MessageBox MB_OK|MB_ICONSTOP "$(PreviousMissing)"
    Abort
FunctionEnd

Function FinishPageShow
  ${If} $CanRunLauncher != 1
    ${NSD_Uncheck} $mui.FinishPage.Run
    ShowWindow $mui.FinishPage.Run ${SW_HIDE}
  ${EndIf}
FunctionEnd

Function RunLauncher
  ; An elevated (or unknown) context must never launch Arbuz, even if a
  ; finish-page checkbox is checked programmatically. Start from the shortcut.
  ${If} $CanRunLauncher == 1
    ExecShell "open" "$INSTDIR\${APP_EXE}"
  ${EndIf}
FunctionEnd

; Replace one name in-place on the same volume; never rename the working
; launch path away first. MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH.
!macro AtomicInstall ITEM DEST
  System::Call 'kernel32::MoveFileExW(w "$StageDir\${ITEM}", w "$INSTDIR\${DEST}", i 9) i.r0'
  StrCmp $0 0 install_stage_failed
!macroend

!macro RestorePayload ITEM CHECK
  ${If} ${FileExists} "$BackupDir\${CHECK}"
    ClearErrors
    Rename "$BackupDir\${ITEM}" "$INSTDIR\${ITEM}"
  ${EndIf}
!macroend

!define WEBVIEW2_CLIENT "Software\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}"
; Source: learn.microsoft.com/microsoft-edge/webview2/concepts/distribution
; EdgeUpdate is a 32-bit registry client. An AllUsers install needs the
; machine runtime, not an elevated administrator's per-user runtime.
Function RequireWebView2
  SetRegView 32
  ReadRegStr $0 HKLM "${WEBVIEW2_CLIENT}" "pv"
  ${If} $0 == ""
  ${OrIf} $0 == "0.0.0.0"
    StrCpy $0 ""
    ${If} $InstallMode == "CurrentUser"
      ReadRegStr $0 HKCU "${WEBVIEW2_CLIENT}" "pv"
    ${EndIf}
  ${EndIf}
  SetRegView 64
  ${If} $0 == ""
  ${OrIf} $0 == "0.0.0.0"
    ; No browser or network action for unattended installations.
    IfSilent missing_webview
    ${If} $LANGUAGE == ${LANG_RUSSIAN}
      MessageBox MB_YESNO|MB_DEFBUTTON2|MB_ICONEXCLAMATION "Для окна лаунчера нужен Microsoft Edge WebView2 Evergreen Runtime. При общей установке поставьте его для всех пользователей, затем повторите установку. Открыть страницу загрузки Microsoft?" IDYES open_webview
    ${Else}
      MessageBox MB_YESNO|MB_DEFBUTTON2|MB_ICONEXCLAMATION "Microsoft Edge WebView2 Evergreen Runtime is required. For an all-users install, install it for all users, then run setup again. Open Microsoft's download page?" IDYES open_webview
    ${EndIf}
    Goto missing_webview
    open_webview:
      ExecShell "open" "https://developer.microsoft.com/microsoft-edge/webview2/#download-section"
    missing_webview:
    SetErrorLevel 3
    Abort
  ${EndIf}
FunctionEnd

!macro VerifySlot DIR FAILED
  ; A matching folder name alone never grants permission to replace it.
  System::Call 'kernel32::GetFileAttributesW(w "${DIR}") i.r0'
  IntOp $1 $0 & 0x400
  StrCmp $1 0 +2
    Goto ${FAILED}
  ClearErrors
  FileOpen $0 "${DIR}\.arbuz-managed-slot-v1" r
  IfErrors ${FAILED}
  FileRead $0 $1
  FileClose $0
  StrCmp $1 "ArbuzLauncher/slot/1" +2
    Goto ${FAILED}
!macroend

!macro CompleteOwnedSlot SLOT FLAG END
  StrCpy ${FLAG} 0
  !insertmacro VerifySlot "$INSTDIR\arbuz-slot-${SLOT}" ${END}
  IfFileExists "$INSTDIR\arbuz-slot-${SLOT}\${APP_EXE}" 0 ${END}
  IfFileExists "$INSTDIR\arbuz-slot-${SLOT}\python312.dll" 0 ${END}
  IfFileExists "$INSTDIR\arbuz-slot-${SLOT}\python3.dll" 0 ${END}
  IfFileExists "$INSTDIR\arbuz-slot-${SLOT}\vcruntime140.dll" 0 ${END}
  IfFileExists "$INSTDIR\arbuz-slot-${SLOT}\vcruntime140_1.dll" 0 ${END}
  IfFileExists "$INSTDIR\arbuz-slot-${SLOT}\python-runtime\python312.zip" 0 ${END}
  IfFileExists "$INSTDIR\arbuz-slot-${SLOT}\python-runtime\_ssl.pyd" 0 ${END}
  IfFileExists "$INSTDIR\arbuz-slot-${SLOT}\python-runtime\_socket.pyd" 0 ${END}
  StrCpy ${FLAG} 1
  ${END}:
!macroend

!macro LockSetupDir FAILED ACCESS
  ; An unshared OPEN_ALWAYS handle serializes two installers/uninstallers
  ; targeting this directory and releases automatically if the process dies.
  System::Call 'kernel32::CreateFileW(w "$INSTDIR\.arbuz-setup-v1.lock", i ${ACCESS}, i 0, p 0, i 4, i 2, p 0) p.r0'
  StrCpy $SetupLock $0
  StrCmp $SetupLock -1 ${FAILED}
!macroend

Section "Install"
  ${If} $InstallMode == "AllUsers"
  ${AndIf} $IsAdmin != 1
    MessageBox MB_OK|MB_ICONSTOP "$(NeedAdminInstall)" /SD IDOK
    SetErrorLevel 2
    Abort
  ${EndIf}

  SetShellVarContext current
  ${If} $InstallMode == "AllUsers"
    SetShellVarContext all
    ReadRegStr $0 HKCU "${APP_KEY}" "InstallDir"
  ${Else}
    ReadRegStr $0 HKLM "${APP_KEY}" "InstallDir"
  ${EndIf}
  ${If} $0 != ""
  ${AndIf} $0 == $INSTDIR
    MessageBox MB_OK|MB_ICONSTOP "This folder belongs to a different installation scope." /SD IDOK
    SetErrorLevel 2
    Abort
  ${EndIf}

  ; One registry/uninstall entry per scope. Do not silently detach another
  ; copy when /D or the directory page selects a different destination.
  ReadRegStr $0 SHCTX "${APP_KEY}" "InstallDir"
  ReadRegStr $1 SHCTX "${UNINST_KEY}" "InstallLocation"
  GetFullPathName $2 "$INSTDIR"
  ${If} $0 != ""
    GetFullPathName $0 "$0"
  ${EndIf}
  ${If} $1 != ""
    GetFullPathName $1 "$1"
  ${EndIf}
  ${If} $0 != ""
  ${AndIf} $0 != $2
    Goto registered_elsewhere
  ${EndIf}
  ${If} $1 != ""
  ${AndIf} $1 != $2
    Goto registered_elsewhere
  ${EndIf}
  Goto registered_target_ok
  registered_elsewhere:
    MessageBox MB_OK|MB_ICONSTOP "Arbuz is already registered in another folder for this user scope. Choose the existing folder to repair, or uninstall that copy before moving it." /SD IDOK
    SetErrorLevel 2
    Abort
  registered_target_ok:
  ${If} $PreviousData != ""
    ${If} $InstallMode != "CurrentUser"
      SetErrorLevel 2
      Abort
    ${EndIf}
    Call ValidatePreviousData
    ${If} ${Errors}
      MessageBox MB_OK|MB_ICONSTOP "$(PreviousMissing)" /SD IDOK
      SetErrorLevel 2
      Abort
    ${EndIf}
  ${EndIf}
  Call RequireWebView2

  ; Extract and verify on the same volume before touching the installed copy.
  SetOutPath $INSTDIR
  !insertmacro LockSetupDir install_stage_failed 0x80000000
  ClearErrors
  GetTempFileName $StageDir "$INSTDIR"
  IfErrors install_stage_failed
  Delete "$StageDir"
  SetOutPath "$StageDir\payload"
  File "/oname=${APP_EXE}" "${ROOT}\src-tauri\target\release\${APP_EXE}"
  File "${ROOT}\src-tauri\python-runtime\windows\python3.dll"
  File "${ROOT}\src-tauri\python-runtime\windows\python312.dll"
  File "${ROOT}\src-tauri\python-runtime\windows\vcruntime140.dll"
  File "${ROOT}\src-tauri\python-runtime\windows\vcruntime140_1.dll"
  SetOutPath "$StageDir\payload\python-runtime"
  File /r "${ROOT}\src-tauri\python-runtime\windows\*.*"
  IfErrors install_stage_failed
  IfFileExists "$StageDir\payload\${APP_EXE}" 0 install_stage_failed
  IfFileExists "$StageDir\payload\python3.dll" 0 install_stage_failed
  IfFileExists "$StageDir\payload\python312.dll" 0 install_stage_failed
  IfFileExists "$StageDir\payload\python-runtime\_ssl.pyd" 0 install_stage_failed
  IfFileExists "$StageDir\payload\python-runtime\_socket.pyd" 0 install_stage_failed
  IfFileExists "$StageDir\payload\python-runtime\python312.zip" 0 install_stage_failed
  ${If} $DeferSlot == 1
    SetOutPath "$StageDir\payload"
    File "/oname=arbuz-activate-v1.exe" "${ROOT}\src-tauri\target\release\bundle\arbuz\arbuz-entry.exe"
    IfErrors install_stage_failed
  ${EndIf}
  SetOutPath "$StageDir"
  File "/oname=entry.exe" "${ROOT}\src-tauri\target\release\bundle\arbuz\arbuz-entry.exe"
  File "/oname=arbuz-launcher.ico" "${ROOT}\installer\icon.ico"
  WriteUninstaller "$StageDir\uninstall.exe"
  IfErrors install_stage_failed
  FileOpen $0 "$StageDir\scope" w
  IfErrors install_stage_failed
  FileWrite $0 "$InstallMode"
  FileClose $0
  IfErrors install_stage_failed

  ${If} $PreviousData != ""
    ClearErrors
    FileOpen $0 "$StageDir\selected-data" w
    IfErrors install_stage_failed
    FileWriteUTF16LE $0 "$PreviousData"
    FileClose $0
    IfErrors install_stage_failed
  ${EndIf}

  ; A previous-generation flat install needs no selector. If interrupted
  ; during migration its original EXE and DLLs remain runnable in place.
  StrCpy $NewSlot "a"
  IfFileExists "$INSTDIR\arbuz-active-slot" 0 slot_chosen
    ClearErrors
    FileOpen $0 "$INSTDIR\arbuz-active-slot" r
    IfErrors install_stage_failed
    FileRead $0 $ActiveFile
    FileClose $0
    StrCmpS $ActiveFile "a" 0 +3
      StrCpy $NewSlot "b"
      Goto slot_chosen
    StrCmpS $ActiveFile "b" slot_chosen 0
    ; A damaged selector doesn't authorize deleting a folder. Preserve the
    ; sole identifiable complete generation; ambiguity requires a human.
    !insertmacro CompleteOwnedSlot "a" $4 recovery_checked_a
    !insertmacro CompleteOwnedSlot "b" $5 recovery_checked_b
    StrCmp $4 $5 ambiguous_selector 0
    StrCmp $4 1 0 slot_chosen
      StrCpy $NewSlot "b"
      Goto slot_chosen
    ambiguous_selector:
      SetOutPath "$INSTDIR"
      RMDir /r "$StageDir"
      MessageBox MB_OK|MB_ICONSTOP "The file arbuz-active-slot is invalid. No slots were changed. Back up the program folder and set that file to exactly a or b (one byte, no newline) for the known complete arbuz-slot-a/b; then retry repair. If neither slot is complete, reinstall into a clean folder after uninstalling." /SD IDOK
      SetErrorLevel 2
      Abort
  slot_chosen:
  ${If} $DeferSlot == 1
    ; A deferred update is only allowed from the *same* complete owned
    ; generation that requested it. Repairs/fresh or flat installs are manual.
    StrCmpS $ActiveFile $PreviousSlot 0 install_stage_failed
    !insertmacro VerifySlot "$INSTDIR\arbuz-slot-$PreviousSlot" install_stage_failed
    ClearErrors
    IfFileExists "$StageDir\payload\arbuz-activate-v1.exe" 0 install_stage_failed
    FileOpen $0 "$StageDir\payload\.arbuz-update-ticket" w
    IfErrors install_stage_failed
    FileWrite $0 "$UpdateTicket"
    FileClose $0
    IfErrors install_stage_failed
  ${EndIf}
  StrCpy $SlotDir "$INSTDIR\arbuz-slot-$NewSlot"
  ClearErrors
  FileOpen $0 "$StageDir\next" w
  IfErrors install_stage_failed
  FileWrite $0 "$NewSlot"
  FileClose $0
  FileOpen $0 "$StageDir\payload\.arbuz-managed-slot-v1" w
  IfErrors install_stage_failed
  FileWrite $0 "ArbuzLauncher/slot/1"
  FileClose $0
  IfErrors install_stage_failed

  ; Do not erase a preexisting unowned folder. Rotate only the INACTIVE
  ; managed slot; neither the selector nor the active generation is touched.
  IfFileExists "$SlotDir\*.*" 0 install_new_slot
    !insertmacro VerifySlot "$SlotDir" install_stage_failed
    ; Don't rotate a still-running previous program's dependencies.
    System::Call 'kernel32::CreateFileW(w "$SlotDir\${APP_EXE}", i 0x40000000, i 0, p 0, i 3, i 0, p 0) p.r0 ?e'
    Pop $1
    ${If} $0 == -1
      ; ERROR_FILE_NOT_FOUND in an already verified owned directory is
      ; repairable. Access denied/sharing violation are NOT "missing".
      StrCmp $1 2 0 install_stage_failed
    ${Else}
      System::Call 'kernel32::CloseHandle(p r0)'
    ${EndIf}
    Rename "$SlotDir" "$StageDir\retired"
    IfErrors install_stage_failed
  install_new_slot:
  SetOutPath "$INSTDIR"
  ClearErrors
  Rename "$StageDir\payload" "$SlotDir"
  IfErrors install_stage_failed
  ${If} $DeferSlot == 1
    ; Do not replace the live shim, selector, registration or uninstaller.
    ; The separate verifier will publish this slot only after real UI readiness.
    RMDir /r "$StageDir"
    Goto install_complete
  ${EndIf}
  ; Only an actually registered flat predecessor owns runtime files at the
  ; installation root. Never remove similarly named user files in a fresh
  ; side-by-side installation, even when uninstalling.
  IfFileExists "$INSTDIR\arbuz-active-slot" no_flat_marker 0
  IfFileExists "$INSTDIR\uninstall.exe" 0 no_flat_marker
  IfFileExists "$INSTDIR\${APP_EXE}" 0 no_flat_marker
  ReadRegStr $0 SHCTX "${APP_KEY}" "InstallDir"
  StrCmp $0 $INSTDIR 0 no_flat_marker
    ClearErrors
    FileOpen $0 "$StageDir\legacy" w
    IfErrors install_stage_failed
    FileWrite $0 "ArbuzLauncher/flat/1"
    FileClose $0
    IfErrors install_stage_failed
    !insertmacro AtomicInstall "legacy" "arbuz-legacy-flat-v1"
  no_flat_marker:
  ; Recover the selection marker left by an older uninstaller. A blank
  ; fresh install means default, while an in-place repair retains its marker.
  ${If} $PreviousData == ""
    IfFileExists "$INSTDIR\arbuz-existing-data-v1" 0 previous_data_scope_done
    ${If} $InstallMode == "CurrentUser"
      ReadRegStr $0 HKCU "${APP_KEY}" "InstallDir"
      ReadRegStr $1 HKCU "${APP_KEY}" "InstallMode"
      ${If} $0 != ""
      ${AndIf} $1 == "CurrentUser"
        GetFullPathName $0 "$0"
        GetFullPathName $1 "$INSTDIR"
        ${If} $0 == $1
          IfFileExists "$INSTDIR\uninstall.exe" previous_data_scope_done 0
        ${EndIf}
      ${EndIf}
    ${EndIf}
    ; Only remove the installer-owned pointer, never the chosen data tree.
    ClearErrors
    Delete "$INSTDIR\arbuz-existing-data-v1"
    IfErrors install_stage_failed
    previous_data_scope_done:
  ${EndIf}
  ; Version-1 uninstall handles both historic flat and side-by-side payloads.
  !insertmacro AtomicInstall "uninstall.exe" "uninstall.exe"
  !insertmacro AtomicInstall "scope" "arbuz-install-scope"
  !insertmacro AtomicInstall "arbuz-launcher.ico" "arbuz-launcher.ico"
  ; This is the single activation boundary for an existing side-by-side
  ; install. During a flat migration the old EXE ignores it; the final
  ; equally atomic replacement activates the first shim. Never unlink either.
  !insertmacro AtomicInstall "next" "arbuz-active-slot"
  !insertmacro AtomicInstall "entry.exe" "${APP_EXE}"
  ${If} $PreviousData != ""
    !insertmacro AtomicInstall "selected-data" "arbuz-existing-data-v1"
  ${EndIf}
  RMDir /r "$StageDir"
  Goto install_payload_ready

  install_stage_failed:
    SetOutPath "$INSTDIR"
    ${If} $StageDir != ""
      RMDir /r "$StageDir"
    ${EndIf}
    MessageBox MB_OK|MB_ICONSTOP "$(Busy)" /SD IDOK
    SetErrorLevel 1
    Abort
  install_payload_ready:

  ${If} $StartMenuChk == 1
    CreateDirectory "$SMPROGRAMS\${APP_NAME}"
    CreateShortcut "$SMPROGRAMS\${APP_NAME}\${APP_NAME}.lnk" "$INSTDIR\${APP_EXE}" "" "$INSTDIR\arbuz-launcher.ico"
  ${EndIf}
  ${If} $DesktopChk == 1
    CreateShortcut "$DESKTOP\${APP_NAME}.lnk" "$INSTDIR\${APP_EXE}" "" "$INSTDIR\arbuz-launcher.ico"
  ${EndIf}

  WriteRegStr SHCTX "${APP_KEY}" "InstallDir" "$INSTDIR"
  WriteRegStr SHCTX "${APP_KEY}" "InstallMode" "$InstallMode"
  WriteRegStr SHCTX "${UNINST_KEY}" "DisplayName" "${APP_NAME}"
  WriteRegStr SHCTX "${UNINST_KEY}" "DisplayIcon" "$INSTDIR\arbuz-launcher.ico"
  WriteRegStr SHCTX "${UNINST_KEY}" "DisplayVersion" "${APP_VERSION}"
  WriteRegStr SHCTX "${UNINST_KEY}" "Publisher" "${APP_PUBLISHER}"
  WriteRegStr SHCTX "${UNINST_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr SHCTX "${UNINST_KEY}" "InstallMode" "$InstallMode"
  WriteRegStr SHCTX "${UNINST_KEY}" "UninstallString" "$\"$INSTDIR\uninstall.exe$\""
  WriteRegStr SHCTX "${UNINST_KEY}" "QuietUninstallString" "$\"$INSTDIR\uninstall.exe$\" /S"
  WriteRegDWORD SHCTX "${UNINST_KEY}" "NoModify" 1
  WriteRegDWORD SHCTX "${UNINST_KEY}" "NoRepair" 1
  ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
  IntFmt $0 "0x%08X" $0
  WriteRegDWORD SHCTX "${UNINST_KEY}" "EstimatedSize" "$0"
  install_complete:
  System::Call 'kernel32::CloseHandle(p $SetupLock)'
SectionEnd

!macro Unstageable ITEM CHECK
  ${If} ${FileExists} "$INSTDIR\${CHECK}"
    ClearErrors
    Rename "$INSTDIR\${ITEM}" "$BackupDir\${ITEM}"
    IfErrors uninstall_restore
  ${EndIf}
!macroend

!macro CheckIdle EXE
  ${If} ${FileExists} "${EXE}"
    System::Call 'kernel32::CreateFileW(w "${EXE}", i 0x40000000, i 0, p 0, i 3, i 0, p 0) p.r0'
    ${If} $0 == -1
      Goto uninstall_failed
    ${EndIf}
    System::Call 'kernel32::CloseHandle(p r0)'
  ${EndIf}
!macroend

Section "Uninstall"
  ; Include DELETE access so the lock can be retired by its own held handle.
  !insertmacro LockSetupDir uninstall_failed 0x80010000
  ClearErrors
  !insertmacro CheckIdle "$INSTDIR\${APP_EXE}"
  !insertmacro CheckIdle "$INSTDIR\arbuz-slot-a\${APP_EXE}"
  !insertmacro CheckIdle "$INSTDIR\arbuz-slot-b\${APP_EXE}"
  SetOutPath "$TEMP"
  GetTempFileName $BackupDir "$INSTDIR"
  IfErrors uninstall_failed
  Delete "$BackupDir"
  CreateDirectory "$BackupDir"
  IfErrors uninstall_failed
  !insertmacro Unstageable "${APP_EXE}" "${APP_EXE}"
  ${If} ${FileExists} "$INSTDIR\arbuz-slot-a\.arbuz-managed-slot-v1"
    !insertmacro VerifySlot "$INSTDIR\arbuz-slot-a" uninstall_restore
  ${EndIf}
  ${If} ${FileExists} "$INSTDIR\arbuz-slot-b\.arbuz-managed-slot-v1"
    !insertmacro VerifySlot "$INSTDIR\arbuz-slot-b" uninstall_restore
  ${EndIf}
  !insertmacro Unstageable "arbuz-slot-a" "arbuz-slot-a\.arbuz-managed-slot-v1"
  !insertmacro Unstageable "arbuz-slot-b" "arbuz-slot-b\.arbuz-managed-slot-v1"
  !insertmacro Unstageable "arbuz-active-slot" "arbuz-active-slot"
  !insertmacro Unstageable "arbuz-launcher.ico" "arbuz-launcher.ico"
  !insertmacro Unstageable "arbuz-install-scope" "arbuz-install-scope"
  !insertmacro Unstageable "arbuz-existing-data-v1" "arbuz-existing-data-v1"
  IfFileExists "$INSTDIR\arbuz-legacy-flat-v1" 0 no_flat_payload
    ClearErrors
    FileOpen $0 "$INSTDIR\arbuz-legacy-flat-v1" r
    IfErrors uninstall_restore
    FileRead $0 $1
    FileClose $0
    StrCmp $1 "ArbuzLauncher/flat/1" 0 no_flat_payload
    !insertmacro Unstageable "arbuz-legacy-flat-v1" "arbuz-legacy-flat-v1"
    !insertmacro Unstageable "python3.dll" "python3.dll"
    !insertmacro Unstageable "python312.dll" "python312.dll"
    !insertmacro Unstageable "python312.zip" "python312.zip"
    !insertmacro Unstageable "vcruntime140.dll" "vcruntime140.dll"
    !insertmacro Unstageable "vcruntime140_1.dll" "vcruntime140_1.dll"
    !insertmacro Unstageable "python-runtime" "python-runtime\*.*"
  no_flat_payload:
  !insertmacro Unstageable "uninstall.exe" "uninstall.exe"
  ClearErrors
  RMDir /r "$BackupDir"
  IfErrors uninstall_restore
  Goto uninstall_ready

  uninstall_restore:
    !insertmacro RestorePayload "arbuz-legacy-flat-v1" "arbuz-legacy-flat-v1"
    !insertmacro RestorePayload "arbuz-slot-a" "arbuz-slot-a\.arbuz-managed-slot-v1"
    !insertmacro RestorePayload "arbuz-slot-b" "arbuz-slot-b\.arbuz-managed-slot-v1"
    !insertmacro RestorePayload "arbuz-active-slot" "arbuz-active-slot"
    !insertmacro RestorePayload "arbuz-launcher.ico" "arbuz-launcher.ico"
    !insertmacro RestorePayload "python3.dll" "python3.dll"
    !insertmacro RestorePayload "python312.dll" "python312.dll"
    !insertmacro RestorePayload "python312.zip" "python312.zip"
    !insertmacro RestorePayload "vcruntime140.dll" "vcruntime140.dll"
    !insertmacro RestorePayload "vcruntime140_1.dll" "vcruntime140_1.dll"
    !insertmacro RestorePayload "arbuz-install-scope" "arbuz-install-scope"
    !insertmacro RestorePayload "arbuz-existing-data-v1" "arbuz-existing-data-v1"
    !insertmacro RestorePayload "python-runtime" "python-runtime\*.*"
    !insertmacro RestorePayload "uninstall.exe" "uninstall.exe"
    !insertmacro RestorePayload "${APP_EXE}" "${APP_EXE}"
    ; Never recursively remove a backup we could not fully restore.
    RMDir "$BackupDir"
  uninstall_failed:
    ${If} $LANGUAGE == ${LANG_RUSSIAN}
      MessageBox MB_OK|MB_ICONSTOP "Файлы программы заняты или недоступны для записи. Закройте лаунчер и повторите. Запись об установке и ваши данные сохранены." /SD IDOK
    ${Else}
      MessageBox MB_OK|MB_ICONSTOP "Program files are in use or not writable. Close the launcher and try again. Registration and user data were kept." /SD IDOK
    ${EndIf}
    SetErrorLevel 1
    Abort
  uninstall_ready:
  Delete "$SMPROGRAMS\${APP_NAME}\${APP_NAME}.lnk"
  RMDir "$SMPROGRAMS\${APP_NAME}"
  Delete "$DESKTOP\${APP_NAME}.lnk"

  DeleteRegKey SHCTX "${UNINST_KEY}"
  DeleteRegKey SHCTX "${APP_KEY}"
  DeleteRegKey /ifempty SHCTX "Software\${APP_PUBLISHER}"

  ; Keep the lock through all program, shortcut and registration changes.
  ; FileDispositionInfo sets delete-pending on this *held* handle. If the
  ; filesystem refuses, leaving the lock file is safer than unlinking a
  ; pathname after another installer may have opened it.
  System::Call 'kernel32::SetFileInformationByHandle(p $SetupLock, i 4, *i 1, i 1) i.r0'
  System::Call 'kernel32::CloseHandle(p $SetupLock)'
  RMDir "$INSTDIR"

  ; User data may be shared with another install or a portable copy.
  ; Uninstall only these program files and leave all user data untouched.
SectionEnd
