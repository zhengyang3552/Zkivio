#!/bin/bash
# 验证满屏无圆角：检查 .chat-window-shell 的 radius/border/shadow，并截图四角
ADB="/c/Program Files/Netease/MuMu/nx_main/adb.exe"
export MSYS_NO_PATHCONV=1
PID=$("$ADB" -s 127.0.0.1:16384 shell pidof com.zmair.kivio | tr -d '\r')
"$ADB" -s 127.0.0.1:16384 forward tcp:9222 localabstract:webview_devtools_remote_$PID >/dev/null
cd C:/Users/Lenovo/Zkivio/build-artifacts || exit 1
node cdp.mjs eval "[...document.querySelectorAll('button')].find(b=>b.innerText.trim()==='跳过引导')?.click(); 's'" >/dev/null
sleep 1
node cdp.mjs eval "[...document.querySelectorAll('.kv-modal button')].find(b=>b.innerText.trim()==='仍要跳过')?.click(); 'ok'" >/dev/null
sleep 3
echo "== chat-window-shell 圆角检查 =="
node cdp.mjs eval "(() => { const sh=document.querySelector('.chat-window-shell'); const cs=getComputedStyle(sh); const r=sh.getBoundingClientRect(); return JSON.stringify({radius: cs.borderRadius, border: cs.borderStyle+' '+cs.borderWidth, shadow: cs.boxShadow.slice(0,30), rect: {x:Math.round(r.x), y:Math.round(r.y), w:Math.round(r.width), h:Math.round(r.height)}, viewport: innerWidth+'x'+innerHeight}); })()"
node cdp.mjs shot shots/90-no-radius.png
