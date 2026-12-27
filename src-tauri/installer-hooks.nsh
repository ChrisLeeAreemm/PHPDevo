; PHPDevo 安装钩子：复制文件前校验安装目录。
;
; 安装版把数据目录、运行时与服务配置全部放在安装目录下（<安装目录>\data、\runtime、\config、\servers…），
; 而 php-cgi-spawner、MySQL 等运行时无法在含空格的路径下工作，因此这里在安装阶段提前拦截含空格的目录；
; 含中文等非 ASCII 字符的目录会在程序启动时由路径校验给出明确错误提示。
!macro NSIS_HOOK_PREINSTALL
  StrCpy $R9 0
  phpdevo_dir_check_loop:
    StrCpy $R8 $INSTDIR 1 $R9
    StrCmp $R8 "" phpdevo_dir_check_done
    StrCmp $R8 " " phpdevo_dir_check_space
    IntOp $R9 $R9 + 1
    Goto phpdevo_dir_check_loop
  phpdevo_dir_check_space:
    MessageBox MB_ICONSTOP "安装目录不能包含空格：$\r$\n$INSTDIR$\r$\n$\r$\nPHPDevo 的数据目录、运行时与服务配置都位于安装目录下，php-cgi-spawner、MySQL 等运行时无法在含空格的路径下工作。$\r$\n请选择纯英文、不含空格的目录（例如 D:\PHPDevo）。"
    Abort
  phpdevo_dir_check_done:
!macroend

; 完成页「运行 PHPDevo」：程序清单为 requireAdministrator（启动需 UAC 提权），
; 安装器自身以普通权限运行，模板默认的 nsis_tauri_utils::RunAsUser 用普通令牌 CreateProcess
; 会失败（ERROR_ELEVATION_REQUIRED）。这里改为 ExecShell，由外壳弹出 UAC 后以管理员启动。
;
; 注意：钩子文件在模板顶部就被 include，此时 MAINBINARYNAME 等宏尚未定义，
; 直接写 ${MAINBINARYNAME} 会被编译成字面量导致路径错误、点击「完成」后无反应；
; 这里必须写实际可执行文件名 phpdevo.exe。
!macro NSIS_HOOK_PREFINISHPAGE
  !undef MUI_FINISHPAGE_RUN_FUNCTION
  !define MUI_FINISHPAGE_RUN_FUNCTION phpdevo_run_app
!macroend

Function phpdevo_run_app
  ExecShell "open" "$INSTDIR\phpdevo.exe"
FunctionEnd
