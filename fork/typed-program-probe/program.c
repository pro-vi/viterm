// A stand-in for a full-screen program that has to work before it can show a letter.
//   program CPU_MS BUILD
// It spends CPU_MS of CPU time on every redraw. The redraw shows the letters typed so far on one row, under rows that
// change with it. Letters that arrive during a redraw wait for the next one, as in any program with one event loop.
// Control-U empties the row, and '!' starts the shell command BUILD. It ends when its terminal does.
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <termios.h>
#include <time.h>
#include <unistd.h>

static double cpu_ms(void) { return clock_gettime_nsec_np(CLOCK_THREAD_CPUTIME_ID) / 1e6; }

// Work a cache can see, rather than an empty loop.
static void work(double ms) {
  static unsigned char area[1 << 18];
  static unsigned at;
  double end = cpu_ms() + ms;
  while (cpu_ms() < end)
    for (int i = 0; i < 2000; i++) area[(at += 4099) & (sizeof area - 1)] += i;
}

static void start(const char *build) {
  if (fork()) return;
  signal(SIGCHLD, SIG_DFL);
  if (!freopen("/dev/null", "r", stdin) || !freopen("/dev/null", "w", stdout)) _exit(1);
  execl("/bin/sh", "sh", "-c", build, NULL);
  _exit(127);
}

int main(int count, char **arguments) {
  if (count != 3) {
    fprintf(stderr, "usage: program CPU_MS BUILD\n");
    return 2;
  }
  struct termios mode;
  if (tcgetattr(0, &mode)) { perror("not on a terminal"); return 1; }
  cfmakeraw(&mode);
  tcsetattr(0, TCSANOW, &mode);
  signal(SIGCHLD, SIG_IGN);

  char typed[512] = "", input[512], screen[8192];
  int length = 0, got = 0;
  for (unsigned redraw = 0;; redraw++) {
    for (int i = 0; i < got; i++) {
      if (input[i] == 21) length = 0;
      else if (input[i] == '!') start(arguments[2]);
      else if (length < 100) typed[length++] = input[i];
    }
    typed[length] = 0;
    work(atof(arguments[1]));
    int used = snprintf(screen, sizeof screen, "\033[H");
    for (int row = 0; row < 20; row++)
      used += snprintf(screen + used, sizeof screen - used,
                       "\033[38;5;%um* \033[0mrow %d, painted again by redraw %u\033[K\r\n", 16 + (redraw + row) % 200,
                       row, redraw);
    used += snprintf(screen + used, sizeof screen - used, "> %s\033[K", typed);
    if (write(1, screen, used) != used) return 1;
    if ((got = (int)read(0, input, sizeof input)) <= 0) return 0;
  }
}
