#!/bin/bash
# 输入框实测：dump composer 结构 → 聚焦 → input text → 读 --kb-inset / visualViewport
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
PID=$("$ADB" -s 127.0.0.1:16384 shell pidof com.zmair.kivio | tr -d '\r')
"$ADB" -s 127.0.0.1:16384 forward tcp:9222 localabstract:webview_devtools_remote_$PID >/dev/null
cd C:/Users/Lenovo/Zkivio/build-artifacts || exit 1
node cdp.mjs eval "location.hash='#chat'" >/dev/null
sleep 2
echo "== composer 结构 =="
node cdp.mjs eval "(() => { const bar=document.querySelector('.chat-composer-shell'); return bar ? bar.innerHTML.replace(/\"/g,\"'\").slice(0,600) : 'no shell'; })()"
echo "== 点击 composer =="
node cdp.mjs eval "(() => { const ta=document.querySelector('.chat-composer-shell textarea'); if(ta){ta.focus(); return 'focused-ta';} const bar=document.querySelector('.chat-composer-shell'); bar?.click(); return 'clicked-bar'; })()"
sleep 1
node cdp.mjs eval "(() => JSON.stringify({tas: [...document.querySelectorAll('textarea')].length, active: document.activeElement?.tagName}))" 
"$ADB" -s 127.0.0.1:16384 shell "input text 'test'"
sleep 2
echo "== IME 弹起后 =="
node cdp.mjs eval "JSON.stringify({kbInset: document.documentElement.style.getPropertyValue('--kb-inset') || '(unset)', vvH: Math.round(window.visualViewport?.height||0), winH: window.innerHeight, active: document.activeElement?.tagName})"
"$ADB" -s 127.0.0.1:16384 shell "dumpsys input_method 2>/dev/null | grep -m2 -E 'mInputShown|mImeWindowVis'"
node cdp.mjs shot shots/91-keyboard.png
