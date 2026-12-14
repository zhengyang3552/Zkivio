run-as com.zmair.kivio cat /proc/7260/environ > /data/local/tmp/env.txt 2>/dev/null
tr '\0' '\n' < /data/local/tmp/env.txt | grep -E '^HOME=|^TMPDIR='
