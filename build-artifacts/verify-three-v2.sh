#!/bin/bash
# 三项修复最终验证（v2）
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
"$ADB" -s 127.0.0.1:16384 shell am start -n com.zmair.kivio/.MainActivity >/dev/null 2>&1
sleep 15
PID=$("$ADB" -s 127.0.0.1:16384 shell pidof com.zmair.kivio | tr -d '\r')
echo "pid=$PID"
"$ADB" -s 127.0.0.1:16384 forward tcp:9222 localabstract:webview_devtools_remote_$PID >/dev/null

echo "== 1) nativeLibraryDir 的可执行素材 =="
NATIVEDIR=$("$ADB" -s 127.0.0.1:16384 shell "cat /proc/$PID/maps" 2>/dev/null | grep -oE "/data/app/[^ ]*/lib/arm64" | head -1 | tr -d '\r')
echo "nativeDir=$NATIVEDIR"
"$ADB" -s 127.0.0.1:16384 shell "ls -l $NATIVEDIR 2>/dev/null" | grep -E "proot|busybox|talloc|shmem"

echo "== 2) 下载工作区（前端触发）=="
cd C:/Users/Lenovo/Zkivio/build-artifacts || exit 1
node cdp.mjs eval "[...document.querySelectorAll('button')].find(b=>b.innerText.trim()==='跳过引导')?.click(); 's'" >/dev/null
sleep 1
node cdp.mjs eval "[...document.querySelectorAll('.kv-modal button')].find(b=>b.innerText.trim()==='仍要跳过')?.click(); 'ok'" >/dev/null
sleep 3
node cdp.mjs eval "location.hash='#chat/settings'" >/dev/null
sleep 2
node cdp.mjs eval "[...document.querySelectorAll('.settings-embedded-nav-item')].find(b=>b.innerText.trim()==='工作区')?.click(); 'ok'" >/dev/null
sleep 2
node cdp.mjs eval "[...document.querySelectorAll('button')].find(b=>b.innerText.includes('下载工作区'))?.click(); 'downloading'" >/dev/null
sleep 12
node cdp.mjs eval "document.querySelector('.kv-scroll')?.innerText.replace(/\n+/g,' | ').slice(0,80)"

echo "== 3) proot + ls（W^X 验证）=="
"$ADB" -s 127.0.0.1:16384 shell "run-as com.zmair.kivio sh -c 'export LD_LIBRARY_PATH=$NATIVEDIR; export PROOT_LOADER=$NATIVEDIR/libproot_loader.so; export PROOT_TMP_DIR=/data/user/0/com.zmair.kivio/rootfs-runtime/proot-tmp; $NATIVEDIR/libproot.so --rootfs=/data/user/0/com.zmair.kivio/rootfs -0 -b /dev -b /proc -b /sys --kill-on-exit -b $NATIVEDIR/libbusybox.so:/bin/busybox /bin/sh -c \"ls /; echo exit=\$?\"' 2>&1 | head -12"
echo "== 4) UI 回归 =="
node cdp.mjs eval "(() => { const sh=document.querySelector('.chat-window-shell'); const cs=getComputedStyle(sh); const texts=[...document.querySelectorAll('*')].filter(e=>e.children.length===0 && e.textContent.trim().length>2 && e.getBoundingClientRect().width>0 && e.getBoundingClientRect().height>0); const bad=texts.filter(e=>getComputedStyle(e).color==='rgba(0, 0, 0, 0)'); return JSON.stringify({radius: cs.borderRadius, transparentText: bad.length}); })()"
node cdp.mjs shot shots/96-three-fixes-final.png
