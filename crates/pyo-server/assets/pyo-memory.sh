#!/bin/sh
# Managed by Pyo: k3s's GOMEMLIMIT, kubelet's settings and compressed
# swap (zram), from this machine's memory at every boot.
mem=$(awk '/^MemTotal:/ { print int($2 / 1024) }' "${PYO_MEMINFO:-/proc/meminfo}")
# k3s's soft memory limit in MiB: 40% of the memory, at least 768 MiB
# (k3s's own heap is 330 to 400 MB: a lower limit keeps its garbage
# collector running all the time).
gomemlimit() {
  limit=$((mem * 2 / 5))
  [ "$limit" -ge 768 ] || limit=768
  echo "$limit"
}
# What kubelet sets aside in MiB, for k3s (kube-reserved: its one process
# holds 500 to 600 MB on a small machine) and for the system
# (system-reserved: sshd, tailscaled, journald, …).
reserved() {
  if [ "$mem" -lt 1536 ]; then
    echo "192 64"
  elif [ "$mem" -lt 3584 ]; then
    echo "384 128"
  elif [ "$mem" -lt 8192 ]; then
    echo "512 256"
  else
    echo "768 256"
  fi
}
# When kubelet frees disk space, at any size. Under 5% free it deletes
# unused images, then evicts pods, and the server counts as short of disk
# (DiskPressure) until it has 1 GiB more than that. k3s's own 10% more
# kept a server whose disk was filled by something else short of disk
# for hours, evicting nearly every pod for space they didn't hold.
# Unused images go from 85% used down to 75%, well before any of that.
# eviction-hard replaces k3s's whole list, which has these two only: no
# memory or inode limits (the reservations above leave the memory room).
disk_settings() {
  printf '  - "%s"\n' 'eviction-hard=imagefs.available<5%,nodefs.available<5%' \
    'eviction-minimum-reclaim=imagefs.available=1Gi,nodefs.available=1Gi' \
    'image-gc-high-threshold=85' 'image-gc-low-threshold=75'
}
case "$1" in
  k3s-env)
    # For k3s's EnvironmentFile: GOMEMLIMIT under 3.5 GB, else nothing.
    if [ "${mem:-0}" -gt 0 ] && [ "$mem" -lt 3584 ]; then
      echo "GOMEMLIMIT=$(gomemlimit)MiB"
    fi
    ;;
  k3s-config)
    # k3s's config drop-in ($2): kubelet's reservations (none when the
    # memory can't be read) and its disk settings.
    [ -n "$2" ] || exit 2
    out=$2
    mkdir -p "$(dirname "$out")"
    {
      echo "# Managed by Pyo: kubelet's settings, from this machine's memory at each start."
      echo 'kubelet-arg+:'
      if [ "${mem:-0}" -gt 0 ]; then
        set -- $(reserved)
        printf '  - "%s"\n' "kube-reserved=memory=$1Mi" "system-reserved=memory=$2Mi"
      fi
      disk_settings
    } > "$out.new" && mv -f "$out.new" "$out"
    ;;
  zram-start)
    [ "${mem:-0}" -gt 0 ] && [ "$mem" -lt 2816 ] || exit 0
    [ -z "$(swapon --show=NAME --noheadings 2>/dev/null)" ] || exit 0
    command -v zramctl >/dev/null && modprobe zram 2>/dev/null || exit 0
    d=$(zramctl --find --size "$((mem / 2))MiB") && mkswap "$d" >/dev/null && swapon -p 100 "$d" && echo "$d" > /run/pyo-zram
    ;;
  zram-stop)
    [ -f /run/pyo-zram ] || exit 0
    d=$(cat /run/pyo-zram)
    swapoff "$d"
    for i in 1 2 3 4 5; do
      zramctl --reset "$d" 2>/dev/null && break
      sleep 1
    done
    rm -f /run/pyo-zram
    ;;
esac
