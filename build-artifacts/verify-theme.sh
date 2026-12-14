#!/bin/bash
# 主题切换验证（单会话完成全部步骤）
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
node cdp.mjs eval "location.hash='#chat/settings'" >/dev/null
sleep 2
node cdp.mjs eval "document.querySelector('.settings-mobile-back')?.click(); 'back'" >/dev/null
sleep 1
node cdp.mjs eval "[...document.querySelectorAll('.settings-embedded-nav-item')].find(b=>b.innerText.trim()==='主题')?.click(); 'ok'" >/dev/null
sleep 2
echo "== 切到石墨 =="
node cdp.mjs eval "(() => { const t=[...document.querySelectorAll('.theme-card')].find(c=>/石墨/.test(c.innerText)); t?.click(); return 'clicked'; })()" >/dev/null
sleep 2
node cdp.mjs eval "JSON.stringify({text: getComputedStyle(document.documentElement).getPropertyValue('--text').trim(), surface: getComputedStyle(document.documentElement).getPropertyValue('--theme-surface').trim(), selected: [...document.querySelectorAll('.theme-card.is-selected')].map(c=>c.innerText.split('\n')[0])})"
node cdp.mjs shot shots/83-theme-graphite.png
echo "== 切回中性 =="
node cdp.mjs eval "(() => { const t=[...document.querySelectorAll('.theme-card')].find(c=>/中性/.test(c.innerText)); t?.click(); return 'clicked'; })()" >/dev/null
sleep 2
node cdp.mjs eval "JSON.stringify({text: getComputedStyle(document.documentElement).getPropertyValue('--text').trim(), selected: [...document.querySelectorAll('.theme-card.is-selected')].map(c=>c.innerText.split('\n')[0])})"
