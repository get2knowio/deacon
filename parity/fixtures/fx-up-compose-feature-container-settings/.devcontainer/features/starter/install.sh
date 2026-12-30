#!/bin/sh
set -e
# The entrypoint records that it ran and whether the container is privileged:
# an unprivileged container mounts /proc/sys read-only, a privileged one does not.
cat > /usr/local/share/conformance-starter.sh <<'SCRIPT'
#!/bin/sh
if awk '$2 == "/proc/sys" { print $4 }' /proc/mounts | grep -q '^ro'; then
	echo unprivileged > /workspace/entrypoint-ran.txt
else
	echo privileged > /workspace/entrypoint-ran.txt
fi
SCRIPT
chmod +x /usr/local/share/conformance-starter.sh
