#!/bin/bash
ADB="/c/Program Files/Netease/MuMu/nx_main/adb.exe"
"$ADB" kill-server >/dev/null 2>&1
sleep 2
"$ADB" start-server >/dev/null 2>&1
sleep 2
"$ADB" connect 127.0.0.1:16384 >/dev/null
sleep 1
PID=$("$ADB" -s 127.0.0.1:16384 shell pidof com.zmair.kivio | tr -d '\r')
"$ADB" -s 127.0.0.1:16384 forward tcp:9222 localabstract:webview_devtools_remote_$PID >/dev/null
echo "pid=$PID"
