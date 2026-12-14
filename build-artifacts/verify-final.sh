#!/bin/bash
# 最终验证：adjustResize 运行时生效 + UI 回归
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

echo "== 窗口软输入模式 =="
"$ADB" -s 127.0.0.1:16384 shell "dumpsys window windows 2>/dev/null | grep -B2 -A6 'com.zmair.kivio' | grep -im3 softInput" 2>/dev/null | head -3
"$ADB" -s 127.0.0.1:16384 shell "dumpsys window 2>/dev/null | grep -im2 'mSoftInputMode'"

echo "== 聚焦 composer + IME =="
cd C:/Users/Lenovo/Zkivio/build-artifacts || exit 1
node cdp.mjs eval "[...document.querySelectorAll('button')].find(b=>b.innerText.trim()==='跳过引导')?.click(); 's'" >/dev/null
sleep 1
node cdp.mjs eval "[...document.querySelectorAll('.kv-modal button')].find(b=>b.innerText.trim()==='仍要跳过')?.click(); 'ok'" >/dev/null
sleep 3
node cdp.mjs eval "location.hash='#chat'" >/dev/null
sleep 2
node cdp.mjs eval "(() => { const ed=document.querySelector('.chat-composer-editor'); ed?.focus(); return 'focus='+(document.activeElement===ed); })()"
sleep 1
"$ADB" -s 127.0.0.1:16384 shell "input text 'test'"
sleep 3
node cdp.mjs eval "JSON.stringify({kbInset: document.documentElement.style.getPropertyValue('--kb-inset') || '(unset)', vvH: Math.round(window.visualViewport?.height||0), winH: window.innerHeight, editorText: (document.querySelector('.chat-composer-editor')?.textContent||'').slice(0,20)})"
"$ADB" -s 127.0.0.1:16384 shell "dumpsys input_method 2>/dev/null | grep -m2 -E 'mInputShown|mImeWindowVis'" 2>/dev/null
node cdp.mjs shot shots/97-keyboard-follow.png
echo "== UI 回归 =="
node cdp.mjs eval "(() => { const sh=document.querySelector('.chat-window-shell'); const cs=getComputedStyle(sh); const texts=[...document.querySelectorAll('*')].filter(e=>e.children.length===0 && e.textContent.trim().length>2 && e.getBoundingClientRect().width>0 && e.getBoundingClientRect().height>0); const bad=texts.filter(e=>getComputedStyle(e).color==='rgba(0, 0, 0, 0)'); return JSON.stringify({radius: cs.borderRadius, transparentText: bad.length}); })()"
