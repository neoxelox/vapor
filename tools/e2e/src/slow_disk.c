// Loaded into a daemon under test. While the file `slow` is in the folder
// SLOW_DISK, each call that waits until the disk has a file takes 1.5 seconds
// longer, and adds a line to the file `waits` there.
#define _GNU_SOURCE
#include <fcntl.h>
#include <limits.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>

static void slow(const char *call, int fd) {
  const char *folder = getenv("SLOW_DISK");
  char path[PATH_MAX], file[PATH_MAX] = "?";
  if (!folder || snprintf(path, sizeof path, "%s/slow", folder) >= (int)sizeof path ||
      access(path, F_OK) != 0)
    return;
#ifdef __APPLE__
  fcntl(fd, F_GETPATH, file);
#else
  snprintf(path, sizeof path, "/proc/self/fd/%d", fd);
  ssize_t length = readlink(path, file, sizeof file - 1);
  if (length > 0) file[length] = 0;
#endif
  snprintf(path, sizeof path, "%s/waits", folder);
  FILE *waits = fopen(path, "a");
  if (waits) {
    fprintf(waits, "%s %s\n", call, file);
    fclose(waits);
  }
  usleep(1500 * 1000);
}

#ifdef __APPLE__
static int slow_fsync(int fd) {
  slow("fsync", fd);
  return fsync(fd);
}

static int slow_fcntl(int fd, int command, ...) {
  va_list arguments;
  va_start(arguments, command);
  void *argument = va_arg(arguments, void *);
  va_end(arguments);
  if (command == F_FULLFSYNC) slow("F_FULLFSYNC", fd);
  if (command == F_BARRIERFSYNC) slow("F_BARRIERFSYNC", fd);
  return fcntl(fd, command, argument);
}

#define IN_PLACE_OF(new, old)                                          \
  __attribute__((used, section("__DATA,__interpose"))) static struct { \
    const void *with, *in_place_of;                                    \
  } the_##old = {(const void *)new, (const void *)old};
IN_PLACE_OF(slow_fsync, fsync)
IN_PLACE_OF(slow_fcntl, fcntl)
#else
#include <dlfcn.h>

int fsync(int fd) {
  slow("fsync", fd);
  return ((int (*)(int))dlsym(RTLD_NEXT, "fsync"))(fd);
}

int fdatasync(int fd) {
  slow("fdatasync", fd);
  return ((int (*)(int))dlsym(RTLD_NEXT, "fdatasync"))(fd);
}
#endif
