#!/bin/bash
# 一条龙：连接模拟器 → 装 APK → 启动 → 跳引导 → 验证文字色与背景兜底
ADB="/c/Program Files/Netease/MuMu/nx_main/adb.exe"
export MSYS_NO_PATHCONV=1
"$ADB" kill-server >/dev/null 2>&1
sleep 2
"$ADB" start-server >/dev/null 2>&1
sleep 2
for i in 1 2 3 4 5 6; do
  out=$("$ADB" connect 127.0.0.1:16384 2>&1 | tail -1)
  case "$out" in *connected*) echo "$out"; break;; esac
  sleep 4
done
"$ADB" -s 127.0.0.1:16384 uninstall com.zmair.kivio >/dev/null 2>&1
"$ADB" -s 127.0.0.1:16384 install -t "C:/Users/Lenovo/Zkivio/build-artifacts/universal/debug/app-universal-debug.apk" 2>&1 | tail -1
"$ADB" -s 127.0.0.1:16384 shell am start -n com.zmair.kivio/.MainActivity >/dev/null 2>&1
sleep 15
PID=$("$ADB" -s 127.0.0.1:16384 shell pidof com.zmair.kivio | tr -d '\r')
echo "pid=$PID"
"$ADB" -s 127.0.0.1:16384 forward tcp:9222 localabstract:webview_devtools_remote_$PID >/dev/null
cd C:/Users/Lenovo/Zkivio/build-artifacts || exit 1
node cdp.mjs eval "[...document.querySelectorAll('button')].find(b=>b.innerText.trim()==='跳过引导')?.click(); 'skip'" >/dev/null
sleep 1
node cdp.mjs eval "[...document.querySelectorAll('.kv-modal button')].find(b=>b.innerText.trim()==='仍要跳过')?.click(); 'ok'"
sleep 3
# 1) 聊天页正文字色（不能是 transparent）
node cdp.mjs eval "(() => { const el=[...document.querySelectorAll('*')].find(e=>e.children.length===0 && e.textContent.trim()==='今天想聊点什么'); const cs=el?getComputedStyle(el):null; return JSON.stringify({emptyStateColor: cs?.color, visible: cs ? cs.color !== 'rgba(0, 0, 0, 0)' : null}); })()"
# 2) 打开侧栏点「插件」，验证点击态背景不是白色
node cdp.mjs eval "document.querySelector('[aria-label=\"展开侧栏\"]')?.click(); 'open'" >/dev/null
sleep 1
node cdp.mjs eval "(() => { const item=[...document.querySelectorAll('.kv-sidebar-nav-item')].find(i=>i.innerText.includes('插件')); item?.click(); return 'tapped'; })()" >/dev/null
sleep 1
node cdp.mjs eval "(() => { const item=[...document.querySelectorAll('.kv-sidebar-nav-item')].find(i=>i.innerText.includes('插件')); const cs=getComputedStyle(item); return JSON.stringify({navBg: cs.backgroundColor, navColor: cs.color}); })()"
node cdp.mjs shot shots/80-text-fixed.png
