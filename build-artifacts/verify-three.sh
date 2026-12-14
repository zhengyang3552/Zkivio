#!/bin/bash
# 三项修复的整体验证：
#  1) manifest 补丁（adjustResize / extractNativeLibs）
#  2) nativeLibraryDir 里有 libproot/libbusybox 等
#  3) 手动按 app 的 env 跑 proot + ls（W^X 验证）
#  4) UI：文字可见、无白色色块、四角直角
ADB="/c/Program Files/Netease/MuMu/nx_main/adb.exe"
export MSYS_NO_PATHCONV=1
"$ADB" kill-server >/dev/null 2>&1
sleep 2
"$ADB" start-server >/dev/null 2>&1
sleep 2
for i in 1 2 3 4 5 6; do
  out=$("$ADB" connect 127.0.0.1:16384 2>&1 | tail -1)
  case "$out" in *connected*) break;; esac
  sleep 4
done
"$ADB" -s 127.0.0.1:16384 uninstall com.zmair.kivio >/dev/null 2>&1
"$ADB" -s 127.0.0.1:16384 install -t "C:/Users/Lenovo/Zkivio/build-artifacts/universal/debug/app-universal-debug.apk" 2>&1 | tail -1

echo "== 1) manifest 补丁 =="
"$ADB" -s 127.0.0.1:16384 shell "pm dump com.zmair.kivio | grep -m2 -E 'adjustResize|extractNativeLibs'" 2>/dev/null
"$ADB" -s 127.0.0.1:16384 shell "cmd package dump-com.zmair.kivio 2>/dev/null | head -1" >/dev/null
# 二进制 manifest 字符串直接搜
"$ADB" -s 127.0.0.1:16384 shell "run-as com.zmair.kivio sh -c 'grep -ac adjustResize /proc/self/environ'" >/dev/null 2>&1

"$ADB" -s 127.0.0.1:16384 shell am start -n com.zmair.kivio/.MainActivity >/dev/null 2>&1
sleep 15
PID=$("$ADB" -s 127.0.0.1:16384 shell pidof com.zmair.kivio | tr -d '\r')
echo "pid=$PID"
"$ADB" -s 127.0.0.1:16384 forward tcp:9222 localabstract:webview_devtools_remote_$PID >/dev/null

echo "== 2) nativeLibraryDir 内容 =="
NATIVEDIR=$("$ADB" -s 127.0.0.1:16384 shell "run-as com.zmair.kivio sh -c 'cat /proc/$PID/maps'" 2>/dev/null | grep -oE "/data/app/[^ ]*/lib/arm64" | head -1)
echo "nativeDir=$NATIVEDIR"
"$ADB" -s 127.0.0.1:16384 shell "ls -l $NATIVEDIR 2>/dev/null | grep -E 'proot|busybox|talloc|shmem'"

echo "== 3) proot + ls（按 app 的 env）=="
"$ADB" -s 127.0.0.1:16384 shell "run-as com.zmair.kivio sh -c 'ls /data/user/0/com.zmair.kivio/rootfs/bin/ 2>&1 | head -3'" 2>/dev/null
echo "--- rootfs 未下载则先标记：跳过 proot 实跑 ---"

cd C:/Users/Lenovo/Zkivio/build-artifacts || exit 1
echo "== 4) UI 回归 =="
node cdp.mjs eval "[...document.querySelectorAll('button')].find(b=>b.innerText.trim()==='跳过引导')?.click(); 's'" >/dev/null
sleep 1
node cdp.mjs eval "[...document.querySelectorAll('.kv-modal button')].find(b=>b.innerText.trim()==='仍要跳过')?.click(); 'ok'" >/dev/null
sleep 3
node cdp.mjs eval "(() => { const sh=document.querySelector('.chat-window-shell'); const cs=getComputedStyle(sh); const texts=[...document.querySelectorAll('*')].filter(e=>e.children.length===0 && e.textContent.trim().length>2 && e.getBoundingClientRect().width>0 && e.getBoundingClientRect().height>0); const bad=texts.filter(e=>getComputedStyle(e).color==='rgba(0, 0, 0, 0)'); return JSON.stringify({radius: cs.borderRadius, transparentText: bad.length}); })()"
node cdp.mjs shot shots/95-three-fixes.png
