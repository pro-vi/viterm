// The programs that the checks run beside a mux server and in its panes, in one binary:
//   client SOCKET SECONDS GAP_MS GIVE_UP_S SUBSCRIBE PANE...
//       asks for the size and cursor of each pane in turn, one request at a time, and prints for each when it was sent and
//       when the reply was there ("r SERIAL SENT_US GOT_US"), and when a thread of its own woke late ("late AT_US BY_US")
//   type SOCKET SECONDS PANE GIVE_UP_S
//       types letters into a pane that runs cat; prints for each when it was sent, when the server replied and when the
//       cursor had moved ("k INDEX SENT_US REPLIED_US SHOWN_US")
//   lists SOCKET PER_SECOND BOARD
//       asks for the list of all panes that often while the first number of BOARD is not 0
//   leave SOCKET TIMES PANE
//       asks for a pane's updates, reads until it stands inside a frame, stops until the server has filled the socket, and
//       closes; TIMES over. Prints for each how much of the frame it had read ("left AT_US READ OF")
//   flood BOARD | work BOARD SLOT THREADS | shell VISITOR_A VISITOR_B | visitor |
//   redraw PERIOD_MS [BOARD] | lines PER_SECOND
//       what runs in panes: prints without a pause while the first number of BOARD is not 0; does pieces of equal work while
//       it is not 0, on that many threads, and counts them in SLOT; starts one program after the other in the foreground;
//       waits; draws the same three rows again every PERIOD_MS, with a BOARD only while its first number is not 0; prints
//       that many new lines a second
//   guard PID...
//       ends those processes if the program that started the guard is gone
//   cost                       how long one piece of the work takes here, at best, in microseconds
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <pthread/qos.h>
#include <signal.h>
#include <spawn.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/resource.h>
#include <sys/socket.h>
#include <sys/time.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <termios.h>
#include <time.h>
#include <unistd.h>

// PDU numbers from codec/src/lib.rs.
enum { ERROR_RESPONSE = 0, LIST_PANES = 3, PANES = 4, UNIT_RESPONSE = 10, SEND_KEY_DOWN = 11, GET_CHANGES = 24, CHANGES = 25, GET_SIZE = 51, SIZE = 52 };
#define COMPRESSED (1ull << 63)
static uint64_t now(void) { return clock_gettime_nsec_np(CLOCK_UPTIME_RAW) / 1000; }

// The priority of a window in front, so that this client's own wait for a CPU is as short as a window's.
static void raise_self(void) {
  setpriority(6 /* PRIO_DARWIN_ROLE */, 0, 1 /* the application in front */);
  pthread_set_qos_class_self_np(QOS_CLASS_USER_INTERACTIVE, 0);
}

static int peer;
static uint8_t in[1 << 23];
static size_t from, upto;
static int put_number(uint8_t *to, uint64_t v) {
  int n = 0;
  for (; v >= 128; v >>= 7) to[n++] = v | 128;
  to[n++] = v;
  return n;
}
static int number(const uint8_t *data, size_t end, size_t *at, uint64_t *v) {
  *v = 0;
  for (int shift = 0; *at < end; shift += 7) {
    uint8_t byte = data[(*at)++];
    *v |= (uint64_t)(byte & 127) << shift;
    if (!(byte & 128)) return 1;
  }
  return 0;
}
static void reach(const char *path) {
  struct sockaddr_un a = {.sun_family = AF_UNIX};
  strlcpy(a.sun_path, path, sizeof a.sun_path);
  peer = socket(AF_UNIX, SOCK_STREAM, 0);
  int one = 1;
  setsockopt(peer, SOL_SOCKET, SO_NOSIGPIPE, &one, sizeof one);
  if (connect(peer, (void *)&a, sizeof a)) { perror("connect"); exit(3); }
  from = upto = 0;
}
static void patience(double seconds) {
  struct timeval t = {(long)seconds, (int)((seconds - (long)seconds) * 1e6)};
  setsockopt(peer, SOL_SOCKET, SO_RCVTIMEO, &t, sizeof t);
}
static void ask(int kind, uint64_t serial, const uint8_t *payload, int size) {
  uint8_t body[96], whole[112];
  int n = put_number(body, serial);
  n += put_number(body + n, kind);
  memcpy(body + n, payload, size);
  n += size;
  int head = put_number(whole, n);
  memcpy(whole + head, body, n);
  if (write(peer, whole, head + n) != head + n) { printf("the server closed the connection\n"); exit(4); }
}
static void ask_pane(int kind, uint64_t serial, int pane) {
  uint8_t payload[12];
  ask(kind, serial, payload, put_number(payload, pane));
}
typedef struct { uint64_t serial, kind; const uint8_t *data; size_t size; int packed; } Frame;
// 1: a whole frame; 0: the time set with patience() passed.
static int next_frame(Frame *f) {
  for (;;) {
    size_t at = from;
    uint64_t length;
    if (number(in, upto, &at, &length) && upto >= at + (length & ~COMPRESSED)) {
      size_t end = at + (length & ~COMPRESSED);
      number(in, end, &at, &f->serial);
      number(in, end, &at, &f->kind);
      *f = (Frame){f->serial, f->kind, in + at, end - at, (length & COMPRESSED) != 0};
      from = end;
      return 1;
    }
    if (from) { memmove(in, in + from, upto - from); upto -= from; from = 0; }
    ssize_t n = read(peer, in + upto, sizeof in - upto);
    if (n < 0 && (errno == EAGAIN || errno == EINTR)) return 0;
    if (n <= 0) { printf("the server closed the connection\n"); exit(4); }
    upto += n;
  }
}
// The reply to a request, past every update that comes before it.
static int reply_to(uint64_t serial, int kind, Frame *f, uint64_t give_up_at) {
  for (;;) {
    if (next_frame(f)) {
      if (f->serial != serial) continue;
      if ((int)f->kind != kind) { printf("the reply to request %llu is of kind %llu\n", serial, f->kind); exit(5); }
      return 1;
    }
    if (now() > give_up_at) return 0;
  }
}

static void *beat(void *unused) {
  (void)unused;
  pthread_set_qos_class_self_np(QOS_CLASS_USER_INTERACTIVE, 0);
  for (;;) {
    uint64_t before = now();
    usleep(2000);
    uint64_t late = now() - before - 2000;
    if (late > 5000) printf("late %llu %llu\n", before, late);
  }
}
static int client(int c, char **v) {
  if (c < 8) return 2;
  raise_self();
  reach(v[2]);
  double seconds = atof(v[3]), give_up = atof(v[5]);
  int gap = (int)(atof(v[4]) * 1000), subscribe = atoi(v[6]), panes = c - 7;
  patience(0.25);
  pthread_t thread;
  pthread_create(&thread, NULL, beat, NULL);
  // Its own range of serials, so that a trace can tell the clients of one server apart.
  uint64_t serial = (uint64_t)getpid() << 20, end = now() + (uint64_t)(seconds * 1e6);
  Frame f;
  // A server that sends updates only to clients that ask for them sends all panes' from the first such request on.
  if (subscribe) ask_pane(GET_CHANGES, ++serial, atoi(v[7]));
  for (int i = 0; now() < end; i++) {
    uint64_t sent = now();
    ask_pane(GET_SIZE, ++serial, atoi(v[7 + i % panes]));
    int got = reply_to(serial, SIZE, &f, sent + (uint64_t)(give_up * 1e6));
    printf("r %llu %llu %llu\n", serial, sent, got ? now() : 0);
    if (!got) return 0;
    usleep(gap);
  }
  return 0;
}

static int cursor(uint64_t *serial, int pane, uint64_t *x, uint64_t give_up_at) {
  Frame f;
  ask_pane(GET_SIZE, ++*serial, pane);
  if (!reply_to(*serial, SIZE, &f, give_up_at)) return 0;
  size_t at = 0;
  uint64_t id;
  return number(f.data, f.size, &at, &id) && number(f.data, f.size, &at, x);
}
static int type(int c, char **v) {
  if (c != 6) return 2;
  raise_self();
  reach(v[2]);
  int pane = atoi(v[4]);
  uint64_t patient = (uint64_t)(atof(v[5]) * 1e6), end = now() + (uint64_t)(atof(v[3]) * 1e6), serial = 0, x, y;
  patience(0.05);
  ask_pane(GET_CHANGES, ++serial, pane);
  if (!cursor(&serial, pane, &x, now() + patient)) { printf("k 0 %llu 0 0\n", now()); return 0; }
  for (int i = 0; now() < end; i++) {
    int enter = x > 60;
    // codec::SendKeyDown: the pane, KeyCode::Char, the character, no modifiers, and the time as the input serial.
    uint8_t p[48];
    int n = put_number(p, pane);
    p[n++] = 0;
    n += put_number(p + n, enter ? 13 : 'a' + i % 26);
    p[n++] = 0;
    n += put_number(p + n, (uint64_t)time(0) * 1000);
    uint64_t sent = now(), replied = 0, shown = 0;
    Frame f;
    ask(SEND_KEY_DOWN, ++serial, p, n);
    if (reply_to(serial, UNIT_RESPONSE, &f, sent + patient)) {
      replied = now();
      for (y = x; now() < sent + patient;) {
        if (!cursor(&serial, pane, &y, sent + patient)) break;
        if (y != x) { shown = now(); break; }
        usleep(500);
      }
    }
    if (!enter || !shown) printf("k %d %llu %llu %llu\n", i, sent, replied, shown);
    if (!shown) return 0;
    if (enter) { usleep(100000); if (!cursor(&serial, pane, &y, now() + patient)) return 0; }
    x = y;
    usleep(60000 + arc4random_uniform(40000));
  }
  return 0;
}

static int leave(int c, char **v) {
  if (c != 5) return 2;
  raise_self();
  for (int i = 0; i < atoi(v[3]); i++) {
    reach(v[2]);
    patience(5);
    ask_pane(GET_CHANGES, 1, atoi(v[4]));
    // Every other time further into the stream, so that it does not always leave inside the first update.
    size_t want = i % 2 ? 5000 : 1;
    for (;;) {
      size_t at = 0;
      uint64_t length = 0;
      // Whole frames go, until the rest is a frame that has begun and not ended.
      while (number(in, upto, &at, &length) && upto >= at + (length & ~COMPRESSED)) {
        at += length & ~COMPRESSED;
        want = want > at ? want - at : 0;
        memmove(in, in + at, upto -= at);
        at = 0;
      }
      if (upto > 0 && !want) {
        usleep(400000); // unread updates fill the socket meanwhile
        printf("left %llu %zu %llu\n", now(), upto, (length & ~COMPRESSED) + at);
        break;
      }
      // An update of a pane that prints is some 400 bytes long, so a small read ends inside it.
      ssize_t n = read(peer, in + upto, 100);
      if (n <= 0) { printf("no update came\n"); return 6; }
      upto += n;
    }
    close(peer);
  }
  return 0;
}

static _Atomic int64_t *board(const char *path) {
  int file = open(path, O_RDWR);
  _Atomic int64_t *b = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, file, 0);
  if (file < 0 || b == MAP_FAILED) { perror(path); exit(1); }
  return b;
}
static int flood(const char *path) {
  static char text[1 << 16];
  _Atomic int64_t *b = board(path);
  int n = 0;
  for (int i = 0; n < (int)sizeof text - 120; i++)
    n += sprintf(text + n, "\033[3%dm%08d\033[0m the quick brown fox jumps over the lazy dog, again and again\r\n", i % 8, i);
  for (;;) {
    while (!b[0]) usleep(20000);
    if (write(1, text, n) < 0) return 1;
  }
}
static int lists(const char *path, double each_second, const char *board_path) {
  _Atomic int64_t *b = board(board_path);
  raise_self();
  reach(path);
  patience(0.25);
  Frame f;
  for (uint64_t serial = 1;; serial++) {
    while (!b[0]) usleep(20000);
    ask(LIST_PANES, serial, NULL, 0);
    uint64_t sent = now();
    if (!reply_to(serial, PANES, &f, sent + 60000000)) return 5;
    printf("l %llu %llu\n", sent, now());
    int64_t left = (int64_t)(1e6 / each_second) - (int64_t)(now() - sent);
    if (left > 0) usleep((useconds_t)left);
  }
}
static void piece(void) { // work a cache can see, rather than an empty loop
  static _Thread_local unsigned char area[1 << 18];
  static _Thread_local unsigned at;
  for (int i = 0; i < 400000; i++) area[(at += 4099) & (sizeof area - 1)] += i;
  __asm__ volatile("" : : "r"(area) : "memory");
}
static struct { _Atomic int64_t *board; int slot; } job;
static void *work_on(void *unused) {
  (void)unused;
  for (;;) {
    while (!job.board[0]) usleep(20000);
    piece();
    // The number after SLOT is how many of a hundred pieces have to be done twice: a loss of a known size.
    if ((int)arc4random_uniform(100) < job.board[job.slot + 1]) piece();
    job.board[job.slot]++;
  }
}
static int work(const char *path, int slot, int threads) {
  job.board = board(path);
  job.slot = slot;
  pthread_t thread;
  while (--threads > 0) pthread_create(&thread, NULL, work_on, NULL);
  work_on(NULL);
  return 0;
}
static int cost(void) {
  uint64_t best = ~0ull;
  for (int i = 0; i < 200; i++) {
    uint64_t t = now();
    piece();
    if (now() - t < best) best = now() - t;
  }
  printf("%llu\n", best);
  return 0;
}

extern char **environ;
// What a shell does: each program gets the terminal, and when it ends the next one does.
static int shell(char **visitors) {
  signal(SIGTTOU, SIG_IGN);
  setpgid(0, 0);
  for (int i = 0;; i++) {
    posix_spawnattr_t how;
    sigset_t none, usual;
    sigemptyset(&none);
    sigemptyset(&usual);
    sigaddset(&usual, SIGTTOU);
    posix_spawnattr_init(&how);
    posix_spawnattr_setflags(&how, POSIX_SPAWN_SETPGROUP | POSIX_SPAWN_SETSIGDEF | POSIX_SPAWN_SETSIGMASK);
    posix_spawnattr_setpgroup(&how, 0);
    posix_spawnattr_setsigdefault(&how, &usual);
    posix_spawnattr_setsigmask(&how, &none);
    pid_t child;
    char *arguments[] = {visitors[i % 2], "visitor", NULL};
    if (posix_spawn(&child, visitors[i % 2], NULL, &how, arguments, environ)) return 1;
    tcsetpgrp(0, child);
    int status;
    while (waitpid(child, &status, 0) < 0 && errno == EINTR) {}
    tcsetpgrp(0, getpgrp());
  }
}

static int redraw(int period, const char *path) {
  _Atomic int64_t *b = path ? board(path) : NULL;
  if (b) usleep(arc4random_uniform(period * 1000));
  for (unsigned step = 0;; step++) {
    // Each program keeps its own times through a pause, so that they do not all draw at once after it.
    while (b && step && !b[0]) usleep(period * 1000);
    printf("%s\033[2K\033[3%um step %u\033[0m of a program\r\n\033[2K that redraws a few rows at a time,\r\n"
           "\033[2K as a full-screen tool does\r\n", step ? "\033[3A" : "", step % 8, step);
    fflush(stdout);
    usleep(period * 1000);
  }
}
static int lines(int each_second) {
  for (unsigned line = 0;; line++) {
    printf("%u %x %x %x that scrolls away and is kept\r\n", line, arc4random(), arc4random(), arc4random());
    if (line % 20 == 0) usleep(20 * 1000000 / each_second);
  }
}

static int guard(int c, char **v) {
  pid_t starter = getppid();
  while (getppid() == starter) usleep(500000);
  for (int i = 2; i < c; i++) kill(atoi(v[i]), SIGCONT), kill(atoi(v[i]), SIGTERM);
  sleep(3);
  for (int i = 2; i < c; i++) kill(atoi(v[i]), SIGKILL);
  return 0;
}

int main(int c, char **v) {
  const char *mode = c > 1 ? v[1] : "";
  setvbuf(stdout, NULL, strcmp(mode, "client") ? _IOLBF : _IOFBF, 1 << 16);
  if (!strcmp(mode, "client")) return client(c, v);
  if (!strcmp(mode, "type")) return type(c, v);
  if (!strcmp(mode, "leave")) return leave(c, v);
  if (!strcmp(mode, "flood") && c == 3) return flood(v[2]);
  if (!strcmp(mode, "work") && c == 5) return work(v[2], atoi(v[3]), atoi(v[4]));
  if (!strcmp(mode, "cost")) return cost();
  if (!strcmp(mode, "shell") && c == 4) return shell(v + 2);
  if (!strcmp(mode, "visitor")) for (;;) pause();
  if (!strcmp(mode, "redraw") && (c == 3 || c == 4)) return redraw(atoi(v[2]), v[3]);
  if (!strcmp(mode, "lists") && c == 5) return lists(v[2], atof(v[3]), v[4]);
  if (!strcmp(mode, "lines") && c == 3) return lines(atoi(v[2]));
  if (!strcmp(mode, "guard")) return guard(c, v);
  return 2;
}
