// The programs the bench runs beside the server, in one binary:
//   helper pane ROWS PERIOD_MS PHASE_MS BOARD SLOT
//       a program in a pane: ROWS rows, then a small redraw every PERIOD_MS (0: never). BOARD is a file of 64-bit
//       counts: while the first is not 0 the redraws are held (SIGUSR1 says that it changed), and in SLOT this
//       program counts its own
//   helper load SPIN BURST SPAWN
//       that many ordinary-priority CPU workers of each kind, until SIGTERM
//   helper wait
//       how late a sleeping thread gets the CPU, as JSON on SIGTERM
//   helper watch PID
//       what that process's main thread is doing, sampled 200 times a second, as JSON on SIGTERM
//   helper guard PID
//       ends that process if the program that started the guard is gone
#include <fcntl.h>
#include <libproc.h>
#include <mach/mach_time.h>
#include <mach/thread_info.h>
#include <math.h>
#include <pthread.h>
#include <signal.h>
#include <spawn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static double now_ms(void) { return clock_gettime_nsec_np(CLOCK_UPTIME_RAW) / 1e6; }
static volatile sig_atomic_t resized, stopped;
static void on_resize(int s) { (void)s; resized = 1; }
static void on_stop(int s) { (void)s; stopped = 1; }
static void on_change(int s) { (void)s; }
// Whether the program that started this one still runs; one that lost it ends by itself.
static pid_t starter;
static int wanted(void) { return !stopped && getppid() == starter; }

// Work a cache can see, rather than an empty loop.
static void steps(int count) {
  static unsigned char area[1 << 18];
  static unsigned at;
  for (int i = 0; i < count; i++) area[(at += 4099) & (sizeof area - 1)] += i;
}
static void busy(double ms) {
  double end = now_ms() + ms;
  while (now_ms() < end) steps(2000);
}

static void rows(int count, unsigned step) {
  char text[16384];
  int used = 0;
  for (int i = 0; i < count && used < (int)sizeof text - 256; i++)
    used += snprintf(text + used, sizeof text - used,
                     "\033[2K\033[38;5;%um* step %u\033[0m row %d of a program that redraws a few rows at a time, "
                     "as a full-screen tool does\r\n", 16 + (step + i) % 200, step, i);
  write(1, text, used);
}

static int pane(int initial, double period, double phase, const char *board_path, int slot) {
  int file = open(board_path, O_RDWR);
  volatile int64_t *board = mmap(NULL, (slot + 1) * sizeof *board, PROT_READ | PROT_WRITE, MAP_SHARED, file, 0);
  if (file < 0 || board == MAP_FAILED) { perror(board_path); return 1; }
  sigset_t signals, none;
  sigemptyset(&none);
  sigemptyset(&signals);
  sigaddset(&signals, SIGUSR1);
  sigaddset(&signals, SIGWINCH);
  signal(SIGWINCH, on_resize);
  signal(SIGUSR1, on_change);
  for (int done = 0; done < initial; done += 40) rows(40, done);
  double next = now_ms() + phase;
  for (unsigned step = 0;;) {
    sigprocmask(SIG_BLOCK, &signals, NULL);
    int was_held = board[0] != 0;
    while ((board[0] || period <= 0) && !resized) sigsuspend(&none);
    sigprocmask(SIG_UNBLOCK, &signals, NULL);
    // The panes go on at their own times, not all at once.
    while (was_held && !board[0] && next <= now_ms()) next += period;
    double left = next - now_ms();
    if (left > 0 && !resized) usleep((useconds_t)(left * 1000));
    if (resized) {
      resized = 0;
      write(1, "\033[H", 3);
      rows(38, step);
      continue;
    }
    if (board[0] || now_ms() < next) continue;
    write(1, "\033[3A", 4);
    rows(3, ++step);
    board[slot]++;
    // A program held up for more than one period does not repay the redraws it missed.
    while (next <= now_ms()) next += period;
  }
}

static double spread(double mean) { return -mean * log(1 - drand48() * 0.999); }

extern char **environ;
static void worker(int kind, const char *self, pid_t parent) {
  srand48(getpid());
  while (getppid() == parent) {
    if (kind == 0) {
      busy(50);
    } else if (kind == 1) {
      busy(spread(5));
      usleep((useconds_t)(spread(5) * 1000));
    } else {
      char *arguments[] = {(char *)self, "job", NULL};
      pid_t child;
      if (posix_spawn(&child, self, NULL, NULL, arguments, environ)) _exit(1);
      waitpid(child, NULL, 0);
    }
  }
  _exit(0);
}

static int load(const char *self, int counts[3]) {
  int total = counts[0] + counts[1] + counts[2], made = 0;
  pid_t *children = calloc(total, sizeof *children), me = getpid();
  signal(SIGTERM, on_stop);
  for (int kind = 0; kind < 3; kind++)
    for (int i = 0; i < counts[kind]; i++) {
      pid_t child = fork();
      if (child < 0) { perror("fork"); stopped = 1; break; }
      if (!child) { signal(SIGTERM, SIG_DFL); worker(kind, self, me); }
      children[made++] = child;
    }
  while (wanted()) sleep(1);
  for (int i = 0; i < made; i++) kill(children[i], SIGTERM);
  for (int i = 0; i < made; i++) waitpid(children[i], NULL, 0);
  return made == total ? 0 : 1;
}

static void raise_thread(void) {
  struct sched_param top = {.sched_priority = sched_get_priority_max(SCHED_OTHER)};
  if (pthread_setschedparam(pthread_self(), SCHED_OTHER, &top)) exit(3);
}

typedef struct { int raised, count; double late[200000], worked, fastest; } Late;
static void *sleeper(void *argument) {
  Late *late = argument;
  if (late->raised) raise_thread();
  mach_timebase_info_data_t base;
  mach_timebase_info(&base);
  while (wanted() && late->count < 200000) {
    double target = now_ms() + 20;
    mach_wait_until((uint64_t)(target * 1e6 * base.denom / base.numer));
    late->late[late->count++] = now_ms() - target;
    if (!late->raised) continue;
    // The same work each time: what it takes beyond the fastest is time the host kept this virtual CPU from running.
    double begun = now_ms();
    steps(100000);
    double took = now_ms() - begun;
    late->worked += took;
    if (!late->fastest || took < late->fastest) late->fastest = took;
  }
  return NULL;
}
static int ascending(const void *a, const void *b) {
  double d = *(const double *)a - *(const double *)b;
  return d > 0 ? 1 : d < 0 ? -1 : 0;
}
static int waiter(void) {
  Late *late[2];
  pthread_t threads[2];
  signal(SIGTERM, on_stop);
  for (int i = 0; i < 2; i++) {
    late[i] = calloc(1, sizeof(Late));
    late[i]->raised = i;
    pthread_create(&threads[i], NULL, sleeper, late[i]);
  }
  for (int i = 0; i < 2; i++) pthread_join(threads[i], NULL);
  printf("{");
  for (int i = 0; i < 2; i++) {
    int n = late[i]->count;
    double *v = late[i]->late, sum = 0;
    for (int k = 0; k < n; k++) sum += v[k];
    qsort(v, n, sizeof *v, ascending);
    printf("%s\"%s\": {\"n\": %d, \"mean\": %.3f, \"p95\": %.3f, \"p99\": %.3f, \"max\": %.3f}", i ? ", " : "",
           i ? "raised" : "ordinary", n, sum / n, v[n * 95 / 100], v[n * 99 / 100], v[n - 1]);
  }
  printf(", \"work_mean\": %.4f, \"work_fastest\": %.4f}\n", late[1]->worked / late[1]->count, late[1]->fastest);
  return 0;
}

// The kernel calls a thread running both while it has a CPU and while it waits for one: on macOS 26.7.1 a thread that
// spun at priority 4 read as running in every sample and had 9% of a CPU. So the share of samples in that state, less
// the CPU time used, is the share the thread spent waiting for a CPU.
static int watch(pid_t pid) {
  static uint64_t threads[16384];
  struct proc_threadinfo now, first;
  long samples = 0, state[8] = {0}, priorities[128] = {0};
  signal(SIGTERM, on_stop);
  raise_thread();
  if (proc_pidinfo(pid, PROC_PIDLISTTHREADS, 0, threads, sizeof threads) <= 0) { perror("threads"); return 1; }
  if (proc_pidinfo(pid, PROC_PIDTHREADINFO, threads[0], &first, sizeof first) != sizeof first) {
    perror("thread");
    return 1;
  }
  double start = now_ms();
  while (wanted()) {
    if (proc_pidinfo(pid, PROC_PIDTHREADINFO, threads[0], &now, sizeof now) != sizeof now) {
      perror("thread");
      return 1;
    }
    samples++;
    state[now.pth_run_state & 7]++;
    priorities[now.pth_curpri & 127]++;
    usleep(5000);
  }
  double took = (now_ms() - start) * 1e6;
  printf("{\"cpu\": %.4f, \"wants_or_has_cpu\": %.4f, \"uninterruptible\": %.4f, \"samples\": %ld, \"priorities\": {",
         (now.pth_user_time + now.pth_system_time - first.pth_user_time - first.pth_system_time) / took,
         (double)state[TH_STATE_RUNNING] / samples, (double)state[TH_STATE_UNINTERRUPTIBLE] / samples, samples);
  const char *comma = "";
  for (int i = 0; i < 128; i++)
    if (priorities[i]) { printf("%s\"%d\": %ld", comma, i, priorities[i]); comma = ", "; }
  printf("}}\n");
  return 0;
}

static int guard(pid_t pid) {
  signal(SIGTERM, on_stop);
  while (wanted()) sleep(1);
  if (stopped) return 0;
  kill(pid, SIGTERM);
  for (int i = 0; i < 10 && !kill(pid, 0); i++) sleep(1);
  if (!kill(pid, 0)) kill(pid, SIGKILL);
  return 0;
}

int main(int count, char **arguments) {
  const char *mode = count > 1 ? arguments[1] : "";
  starter = getppid();
  if (!strcmp(mode, "pane") && count == 7)
    return pane(atoi(arguments[2]), atof(arguments[3]), atof(arguments[4]), arguments[5], atoi(arguments[6]));
  if (!strcmp(mode, "load") && count == 5)
    return load(arguments[0], (int[3]){atoi(arguments[2]), atoi(arguments[3]), atoi(arguments[4])});
  if (!strcmp(mode, "job")) { busy(40); return 0; }
  if (!strcmp(mode, "wait")) return waiter();
  if (!strcmp(mode, "watch") && count == 3) return watch(atoi(arguments[2]));
  if (!strcmp(mode, "guard") && count == 3) return guard(atoi(arguments[2]));
  fprintf(stderr, "usage: helper pane ROWS PERIOD_MS PHASE_MS BOARD SLOT | load SPIN BURST SPAWN | wait | "
                  "watch PID | guard PID\n");
  return 2;
}
