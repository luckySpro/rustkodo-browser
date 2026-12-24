; 产品从 “RustKodo Browser” 改名为 “BucketFerry”。安装目录和卸载信息都按产品名区分，
; 不处理的话升级后会同时留下新旧两个程序。这里在新版装好后静默卸载旧版。
; 账号、任务清单和设置在 %APPDATA%\RustKodo，不在安装目录里，不受影响。
!define OLD_PRODUCT "RustKodo Browser"
!define OLD_UNINSTKEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\${OLD_PRODUCT}"

!macro NSIS_HOOK_POSTINSTALL
  ; SetLnkAppUserModelId 会改写 $0–$5，这里只能用 $R8、$R9
  Push $R8
  Push $R9
  ReadRegStr $R8 HKCU "${OLD_UNINSTKEY}" "UninstallString"
  ${If} $R8 != ""
    ; 去掉首尾引号，$R9 = 旧安装目录
    StrCpy $R8 $R8 -1 1
    ${GetParent} $R8 $R9

    ; 自动升级时安装程序默认不建快捷方式，按旧版已有的位置补上
    CreateShortcut "$SMPROGRAMS\${PRODUCTNAME}.lnk" "$INSTDIR\${MAINBINARYNAME}.exe"
    !insertmacro SetLnkAppUserModelId "$SMPROGRAMS\${PRODUCTNAME}.lnk"
    ${If} ${FileExists} "$DESKTOP\${OLD_PRODUCT}.lnk"
      CreateShortcut "$DESKTOP\${PRODUCTNAME}.lnk" "$INSTDIR\${MAINBINARYNAME}.exe"
      !insertmacro SetLnkAppUserModelId "$DESKTOP\${PRODUCTNAME}.lnk"
    ${EndIf}

    ; 用户把新版装进了旧目录时不能运行旧卸载程序，否则会删掉刚装好的主程序
    ${If} $R9 != $INSTDIR
    ${AndIf} ${FileExists} "$R8"
      ; _?= 让卸载程序在原地运行，ExecWait 才能等到它结束；它不会删除自身，随后手动清理
      ExecWait '"$R8" /S _?=$R9'
      Delete "$R8"
      RMDir "$R9"
    ${EndIf}
    DeleteRegKey HKCU "${OLD_UNINSTKEY}"
    Delete "$SMPROGRAMS\${OLD_PRODUCT}.lnk"
    Delete "$DESKTOP\${OLD_PRODUCT}.lnk"
  ${EndIf}
  Pop $R9
  Pop $R8
!macroend
