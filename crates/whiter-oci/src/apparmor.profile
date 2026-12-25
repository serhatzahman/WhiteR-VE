# Confines the containers of stacks. Loaded by whiterd.
#
# Like the default profile of Podman, but processes of a container may send signals to each other
# although they cannot gain privileges. On Ubuntu such processes run under a combination of this
# profile and the one of crun, which the default profile takes for a stranger.

#include <tunables/global>

profile whiter-stack flags=(attach_disconnected,mediate_deleted) {
  #include <abstractions/base>

  network,
  capability,
  file,
  umount,

  signal (receive) peer=unconfined,
  signal (receive) peer=/usr/bin/podman,
  signal (receive) peer={podman,crun,runc,conmon,whiterd},
  signal (send, receive) peer="{,**//&}whiter-stack{,//&**}",
  ptrace (trace, read, tracedby, readby) peer="{,**//&}whiter-stack{,//&**}",
  unix peer=(label="{,**//&}whiter-stack{,//&**}"),

  deny mount,

  deny @{PROC}/* w,
  deny @{PROC}/{[^1-9],[^1-9][^0-9],[^1-9s][^0-9y][^0-9s],[^1-9][^0-9][^0-9][^0-9]*}/** w,
  deny @{PROC}/sys/[^k]** w,
  deny @{PROC}/sys/kernel/{?,??,[^s][^h][^m]**} w,
  deny @{PROC}/sysrq-trigger rwklx,
  deny @{PROC}/kcore rwklx,

  deny /sys/[^f]*/** wklx,
  deny /sys/f[^s]*/** wklx,
  deny /sys/fs/[^c]*/** wklx,
  deny /sys/fs/c[^g]*/** wklx,
  deny /sys/fs/cg[^r]*/** wklx,
  deny /sys/firmware/** rwklx,
  deny /sys/devices/virtual/powercap/** rwklx,
  deny /sys/kernel/security/** rwklx,
}
