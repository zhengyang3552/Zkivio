#!/bin/bash
# proot W^X 验证（nativeLibraryDir 通过 pm path 推导）
ADB="/c/Program Files/Netease/MuMu/nx_main/adb.exe"
export MSYS_NO_PATHCONV=1
"$ADB" start-server >/dev/null 2>&1; sleep 1
"$ADB" connect 127.0.0.1:16384 >/dev/null 2>&1; sleep 1
APKPATH=$("$ADB" -s 127.0.0.1:16384 shell pm path com.zmair.kivio 2>/dev/null | head -1 | sed 's/^package://' | tr -d '\r')
APPDIR=$(dirname "$APKPATH")
NATIVEDIR="$APPDIR/lib/arm64"
echo "nativeDir=$NATIVEDIR"
"$ADB" -s 127.0.0.1:16384 shell "ls -l $NATIVEDIR 2>/dev/null" | grep -E "proot|busybox|talloc|shmem"
echo "== proot --version =="
"$ADB" -s 127.0.0.1:16384 shell "run-as com.zmair.kivio sh -c 'export LD_LIBRARY_PATH=$NATIVEDIR; $NATIVEDIR/libproot.so --version' 2>&1 | head -2"
echo "== proot + ls /（完整链路）=="
"$ADB" -s 127.0.0.1:16384 shell "run-as com.zmair.kivio sh -c 'export LD_LIBRARY_PATH=$NATIVEDIR; export PROOT_LOADER=$NATIVEDIR/libproot_loader.so; export PROOT_TMP_DIR=/data/user/0/com.zmair.kivio/rootfs-runtime/proot-tmp; export PROOT_NO_SECCOMP=1; $NATIVEDIR/libproot.so --rootfs=/data/user/0/com.zmair.kivio/rootfs -0 -b /dev -b /proc -b /sys --kill-on-exit -b $NATIVEDIR/libbusybox.so:/bin/busybox /bin/sh -c \"ls / ; echo exit=\$?\"' 2>&1 | head -14"
