/* pallet-exec ROOT DIR UID GID PROGRAM [ARGS...]
 * chroot into ROOT, cd to DIR, drop to UID/GID and exec PROGRAM.
 * Static helper for the fast-boot init; the runtime image needs no tools. */
#include <grp.h>
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>

int main(int argc, char **argv)
{
    if (argc < 6) {
        fprintf(stderr, "usage: pallet-exec ROOT DIR UID GID PROGRAM [ARGS...]\n");
        return 2;
    }
    if (chroot(argv[1]) || chdir(argv[2])) {
        perror("pallet-exec: chroot");
        return 1;
    }
    gid_t gid = (gid_t)atoi(argv[4]);
    uid_t uid = (uid_t)atoi(argv[3]);
    if (setgroups(1, &gid) || setgid(gid) || setuid(uid)) {
        perror("pallet-exec: drop privileges");
        return 1;
    }
    execv(argv[5], argv + 5);
    perror("pallet-exec: exec");
    return 1;
}
