// Loaded into an unchanged mux server with DYLD_INSERT_LIBRARIES. It writes to the file named in FAULTS_TRACE, which the
// check maps too, so that nothing here waits for a reader:
//   - every job of the main thread (one task taken from the executor's queue, until it returns): how long it ran, how much
//     of that was a wait for a lock and how much was CPU time; and for a job over FAULTS_SLOW_MS where the thread stood
//   - with FAULTS_EVENTS=1 also each job, each read from a socket and each frame written to one, with its serial and the
//     number of bytes from the client that lay unread at that moment
// The check stages a fault by writing a request into the same file (struct Shared).
//
// The main thread's jobs are told apart by the two calls in promise::spawn::SimpleExecutor::tick: the first takes a task
// from the queue, the second runs it. The addresses behind them come from FAULTS_TICK (see faultlib.py). Rust keeps frame
// pointers on macOS, so a look at a few frames says which of the two calls a lock or a wait belongs to.
#include <dispatch/dispatch.h>
#include <errno.h>
#include <fcntl.h>
#include <libproc.h>
#include <mach-o/dyld.h>
#include <mach-o/loader.h>
#include <mach/mach.h>
#include <mach/mach_vm.h>
#include <pthread.h>
#include <pthread/qos.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

#define FRAMES 28
#define SLOW 512
#define OTHERS 8
enum { READ = 1, FRAME = 2, JOB = 3, HELD_UP = 4 };
typedef struct { uint64_t at, a, b, c; uint32_t kind, fd; } Event;
typedef struct {
  uint64_t at, us, lock_us, cpu_us, longest_lock_us;
  uint64_t lock_frames[FRAMES], frames[FRAMES]; // the wait that took longest; the main thread halfway into the job
  // Who held the lock that the main thread waited for, and, when that thread waited for another lock itself, who held that
  // one: their frames when first seen, how often each was looked at, and how many threads had the second lock in turn.
  uint64_t holder[FRAMES], next_holder[FRAMES], looks, holder_waited, next_holders;
  // From the first look to the last: how long that was, the holder's CPU time in it, and its priority, least and most.
  uint64_t holder_seen_us, holder_cpu_us, holder_least, holder_most;
} Slow;
typedef struct {
  _Atomic uint64_t ready, slide, slow_ms;
  // The main thread's jobs so far. longest_us can be set to 0 by the check, to start a new count.
  _Atomic uint64_t jobs, busy_us, lock_us, longest_us, running_since;
  _Atomic uint64_t hist[40]; // by the logarithm of the microseconds
  // Requests. Each is counted down by the thread that carries it out.
  _Atomic int64_t hold_main_ms;   // the main thread sleeps this long within a job, once
  _Atomic int64_t exit_in_lookup; // so many lookups find that the program ended after they had begun
  _Atomic int64_t crash_lookup;   // so many lookups on a thread of their own panic halfway
  _Atomic int64_t hold_lookup_ms; // a lookup on a thread of its own takes this much longer, once
  char visitor[32];               // how the names of the programs begin that exit_in_lookup may end
  _Atomic uint64_t lookups, exited, crashed, held;
  // Every 4 ms, while the main thread waits for a lock: how often it was looked at, how often the holder was known, how often
  // that thread waited for another lock itself, and which locks those were, each with the holder's frames at the first look.
  uint64_t wait_looks, holder_known, holder_waited, holder_running;
  struct { uint64_t lock, looks, frames[FRAMES]; } others[OTHERS];
  _Atomic uint64_t slow_count;
  Slow slow[SLOW];
  _Atomic uint64_t event_count;
  uint64_t event_room;
  // The last program that the main thread started: when it called fork, when that returned to it, when the child ran, when
  // the child asked for its program, and when the main thread, which waits for that, knew that it had it.
  _Atomic uint64_t fork_called, fork_returned, child_ran, child_asked, child_replaced;
  Event events[];
} Shared;

static Shared *S;
static uintptr_t take_task, run_task;
static int events;
static uint64_t now(void) { return clock_gettime_nsec_np(CLOCK_UPTIME_RAW) / 1000; }
static uint64_t cpu(void) { return clock_gettime_nsec_np(CLOCK_THREAD_CPUTIME_ID) / 1000; }
static void event(uint32_t kind, uint32_t fd, uint64_t a, uint64_t b, uint64_t c) {
  if (!events) return;
  uint64_t i = atomic_fetch_add(&S->event_count, 1);
  if (i < S->event_room) S->events[i] = (Event){now(), a, b, c, kind, fd};
}

// What the main thread is doing. Only that thread writes these, but for `sampled`.
static struct { uint64_t since, cpu, lock_us, longest_lock_us; uint64_t lock_frames[FRAMES]; } job;
static uint64_t sampled[FRAMES];
static _Atomic uint64_t sampled_for;

// Which thread took a lock last, and which lock a thread waits for, each in a table by a hash of the address or the port.
// Two locks can share a place; then a holder is not known, or, rarely, the wrong one.
#define PLACES 65536
static struct { _Atomic uintptr_t lock; _Atomic uint32_t port; } taken[PLACES];
static struct { _Atomic uint32_t port; _Atomic uintptr_t lock; } wanted[PLACES];
static uint32_t place(uintptr_t of) { return (uint32_t)((of >> 4) * 2654435761u) % PLACES; }
static uint32_t my_port(void) { return pthread_mach_thread_np(pthread_self()); }
static void takes(void *mutex) {
  uint32_t i = place((uintptr_t)mutex);
  atomic_store_explicit(&taken[i].lock, (uintptr_t)mutex, memory_order_relaxed);
  atomic_store_explicit(&taken[i].port, my_port(), memory_order_relaxed);
}
static void wants(uint32_t port, void *mutex) {
  uint32_t i = place((uintptr_t)port << 4);
  wanted[i].port = port;
  wanted[i].lock = (uintptr_t)mutex;
}
static uint32_t holder_of(uintptr_t lock) {
  uint32_t i = place(lock);
  return lock && taken[i].lock == lock ? taken[i].port : 0;
}
static uintptr_t wanted_by(uint32_t port) {
  uint32_t i = place((uintptr_t)port << 4);
  return port && wanted[i].port == port ? wanted[i].lock : 0;
}
static _Atomic uintptr_t main_wants;
static struct {
  uint64_t job, holder[FRAMES], next_holder[FRAMES], looks, holder_waited, next_holders, seen_us, cpu_us, least, most, at, cpu;
  uint32_t last, port;
} seen;

static void own_frames(uint64_t *out) {
  uintptr_t *fp = __builtin_frame_address(0);
  for (int i = 0; i < FRAMES; i++) {
    out[i] = fp ? fp[1] - S->slide : 0;
    if (fp) fp = (uintptr_t *)fp[0] > fp ? (uintptr_t *)fp[0] : NULL;
  }
}
static int taking_a_task(void) {
  uintptr_t *fp = __builtin_frame_address(0);
  for (int i = 0; i < 20 && fp; i++, fp = (uintptr_t *)fp[0]) { // three in a release build, more in a debug build
    if (fp[1] == take_task) return 1;
    if (fp[1] == run_task) return 0;
  }
  return 0;
}
static void job_ends(void) {
  if (!job.since) return;
  uint64_t t = now(), us = t - job.since, used = cpu();
  int bucket = 0;
  for (uint64_t v = us; v > 1; v >>= 1) bucket++;
  S->jobs++;
  S->busy_us += us;
  S->lock_us += job.lock_us;
  S->hist[bucket < 40 ? bucket : 39]++;
  if (us > S->longest_us) S->longest_us = us;
  if (us > S->slow_ms * 1000) {
    uint64_t i = S->slow_count;
    if (i < SLOW) {
      Slow *s = &S->slow[i];
      *s = (Slow){job.since, us, job.lock_us, used - job.cpu, job.longest_lock_us};
      memcpy(s->lock_frames, job.lock_frames, sizeof job.lock_frames);
      if (sampled_for == job.since) memcpy(s->frames, sampled, sizeof sampled);
      if (seen.job == job.since) {
        memcpy(s->holder, seen.holder, sizeof seen.holder);
        memcpy(s->next_holder, seen.next_holder, sizeof seen.next_holder);
        s->looks = seen.looks;
        s->holder_waited = seen.holder_waited;
        s->next_holders = seen.next_holders;
        s->holder_seen_us = seen.seen_us;
        s->holder_cpu_us = seen.cpu_us;
        s->holder_least = seen.least;
        s->holder_most = seen.most;
      }
    }
    S->slow_count++;
  }
  event(JOB, 0, us, job.lock_us, used - job.cpu);
  job.since = 0;
  S->running_since = 0;
}
static void job_begins(void) {
  job.cpu = cpu();
  job.lock_us = job.longest_lock_us = 0;
  S->running_since = job.since = now();
}

static void waited_for(uint64_t us) {
  job.lock_us += us;
  if (job.since && us > job.longest_lock_us) {
    job.longest_lock_us = us;
    if (us > 5000) own_frames(job.lock_frames);
  }
}
static int on_lock(pthread_mutex_t *mutex) {
  if (!S) return pthread_mutex_lock(mutex);
  if (!pthread_main_np()) {
    int result = pthread_mutex_trylock(mutex);
    if (result == EBUSY) {
      uint32_t port = my_port();
      wants(port, mutex);
      result = pthread_mutex_lock(mutex);
      wants(port, NULL);
    }
    if (!result) takes(mutex);
    return result;
  }
  int taking = taking_a_task();
  if (taking) {
    job_ends();
  } else if (job.since && S->hold_main_ms > 0) {
    usleep((useconds_t)atomic_exchange(&S->hold_main_ms, 0) * 1000);
  }
  int result = pthread_mutex_trylock(mutex);
  if (result == EBUSY) {
    uint64_t t = now();
    main_wants = (uintptr_t)mutex;
    result = pthread_mutex_lock(mutex);
    main_wants = 0;
    waited_for(now() - t);
  }
  if (!result) takes(mutex);
  if (taking) job_begins();
  return result;
}
// parking_lot's locks wait on a condition variable of the thread (0.12.5).
static int on_condition(pthread_cond_t *condition, pthread_mutex_t *mutex) {
  if (!S || !job.since || !pthread_main_np()) return pthread_cond_wait(condition, mutex);
  uint64_t t = now();
  int result = pthread_cond_wait(condition, mutex);
  waited_for(now() - t);
  return result;
}
// How the main thread waits for its next task: std::thread::park (Rust 1.94.1).
static intptr_t on_park(dispatch_semaphore_t semaphore, dispatch_time_t until) {
  int taking = S && pthread_main_np() && taking_a_task();
  if (taking) job.since = S->running_since = 0;
  intptr_t result = dispatch_semaphore_wait(semaphore, until);
  if (taking) job_begins();
  return result;
}

static int is_socket(int fd) {
  struct stat s;
  return !fstat(fd, &s) && S_ISSOCK(s.st_mode);
}
static ssize_t was_read(int fd, ssize_t n) {
  int error = errno;
  if (events && n > 0 && pthread_main_np() && is_socket(fd)) event(READ, fd, n, 0, 0);
  errno = error;
  return n;
}
static ssize_t on_read(int fd, void *to, size_t n) {
  ssize_t got = read(fd, to, n);
  // The child's end of this pipe closes when its program has been replaced.
  if (!got && S && S->fork_returned && !S->child_replaced && pthread_main_np()) S->child_replaced = now();
  return was_read(fd, got);
}
static pid_t on_fork(void) {
  if (!S || !pthread_main_np()) return fork();
  S->fork_returned = S->child_ran = S->child_asked = S->child_replaced = 0;
  S->fork_called = now();
  pid_t child = fork();
  if (child) S->fork_returned = now();
  else S->child_ran = now();
  return child;
}
static int on_exec(const char *file, char *const arguments[]) {
  if (S) S->child_asked = now();
  return execvp(file, arguments);
}
static ssize_t on_recv(int fd, void *to, size_t n, int flags) { return was_read(fd, recv(fd, to, n, flags)); }

static uint64_t left_of_frame[4096]; // bytes of the frame that a socket still has to take
static const uint8_t *number(const uint8_t *at, const uint8_t *end, uint64_t *value) {
  *value = 0;
  for (int shift = 0; at < end; shift += 7) {
    *value |= (uint64_t)(*at & 127) << shift;
    if (!(*at++ & 128)) break;
  }
  return at;
}
static ssize_t write_with(ssize_t (*how)(int, const void *, size_t, int), int fd, const void *from, size_t n, int flags) {
  if (!events || !pthread_main_np() || fd >= 4096 || !is_socket(fd)) return how(fd, from, n, flags);
  int unread = 0, whole = !left_of_frame[fd];
  ioctl(fd, FIONREAD, &unread);
  uint64_t length = 0, serial = 0, kind = 0, total = 0;
  if (whole) {
    const uint8_t *start = from, *end = start + n, *body = number(start, end, &length);
    length &= ~(1ull << 63);
    total = body - start + length;
    number(number(body, end, &serial), end, &kind);
  }
  ssize_t sent = how(fd, from, n, flags);
  int error = errno;
  if (sent > 0) {
    if (whole) event(FRAME, fd, serial, kind, unread);
    left_of_frame[fd] = whole ? (total > (uint64_t)sent ? total - sent : 0)
                              : (left_of_frame[fd] > (uint64_t)sent ? left_of_frame[fd] - sent : 0);
  } else if (sent < 0 && error == EAGAIN) {
    event(HELD_UP, fd, unread, n, 0);
  }
  errno = error;
  return sent;
}
static ssize_t plain_write(int fd, const void *from, size_t n, int flags) { return write(fd, from, n); }
static ssize_t on_write(int fd, const void *from, size_t n) { return write_with(plain_write, fd, from, n, 0); }
static ssize_t on_send(int fd, const void *from, size_t n, int flags) { return write_with(send, fd, from, n, flags); }

// A lookup asks for the path of a program and then for its folder.
static _Thread_local int looked_up;
static int take_one(_Atomic int64_t *count) {
  int64_t left = *count;
  while (left > 0)
    if (atomic_compare_exchange_weak(count, &left, left - 1)) return 1;
  return 0;
}
static void end_the_program(int pid) {
  char name[64] = "";
  if (S->exit_in_lookup <= 0 || proc_name(pid, name, sizeof name) <= 0 || strncmp(name, S->visitor, strlen(S->visitor))) return;
  if (!take_one(&S->exit_in_lookup)) return;
  kill(pid, SIGKILL);
  // Until its parent has collected it: from then on the number names nothing.
  for (int i = 0; i < 400 && !kill(pid, 0); i++) usleep(500);
  S->exited++;
}
static int on_path(int pid, void *to, uint32_t size) {
  if (!S) return proc_pidpath(pid, to, size);
  uint64_t count = atomic_fetch_add(&S->lookups, 1);
  looked_up = 1;
  if (!pthread_main_np() && S->hold_lookup_ms > 0) {
    usleep((useconds_t)atomic_exchange(&S->hold_lookup_ms, 0) * 1000);
    S->held++;
  }
  if (count % 2) end_the_program(pid); // the others lose it between the two questions
  return proc_pidpath(pid, to, size);
}
static int on_info(int pid, int flavor, uint64_t argument, void *to, int size) {
  if (S && flavor == PROC_PIDVNODEPATHINFO) end_the_program(pid);
  return proc_pidinfo(pid, flavor, argument, to, size);
}
// The standard library's Instant::now() unwraps this call's result (Rust 1.94.1), so an error from it is a panic in the
// middle of the server's own code, on the thread that makes the lookup.
static int on_clock(clockid_t clock, struct timespec *to) {
  if (S && looked_up && !pthread_main_np()) {
    looked_up = 0;
    if (take_one(&S->crash_lookup)) {
      S->crashed++;
      errno = EINVAL;
      return -1;
    }
  }
  return clock_gettime(clock, to);
}

static int peek(uint64_t from, void *to, size_t n) {
  mach_vm_size_t got = 0;
  return !mach_vm_read_overwrite(mach_task_self(), from, n, (mach_vm_address_t)to, &got) && got == n;
}
static int stack_of(thread_t thread, uint64_t *out) {
  arm_thread_state64_t state;
  mach_msg_type_number_t count = ARM_THREAD_STATE64_COUNT;
  if (thread_get_state(thread, ARM_THREAD_STATE64, (thread_state_t)&state, &count)) return 0;
  uint64_t fp = arm_thread_state64_get_fp(state), next[2];
  memset(out, 0, FRAMES * sizeof *out);
  out[0] = arm_thread_state64_get_pc(state) - S->slide;
  for (int i = 1; i < FRAMES && fp && peek(fp, next, sizeof next); i++) {
    out[i] = next[1] - S->slide;
    if (next[0] <= fp) break;
    fp = next[0];
  }
  return 1;
}
static void look_at_holder(uint64_t since) {
  uint32_t port = holder_of(main_wants);
  if (!port) return;
  if (seen.job != since) {
    memset(&seen, 0, sizeof seen);
    seen.job = since;
    stack_of(port, seen.holder);
  }
  seen.looks++;
  thread_extended_info_data_t info;
  mach_msg_type_number_t count = THREAD_EXTENDED_INFO_COUNT;
  if (!thread_info(port, THREAD_EXTENDED_INFO, (thread_info_t)&info, &count)) {
    uint64_t used = (info.pth_user_time + info.pth_system_time) / 1000, priority = info.pth_priority;
    if (seen.port != port) { // the first look, or the lock went to another thread meanwhile
      seen.port = port;
    } else {
      seen.seen_us += now() - seen.at;
      seen.cpu_us += used - seen.cpu;
    }
    seen.at = now();
    seen.cpu = used;
    if (!seen.least || priority < seen.least) seen.least = priority;
    if (priority > seen.most) seen.most = priority;
  }
  uintptr_t second = wanted_by(port);
  uint32_t next = holder_of(second);
  if (!second) return;
  seen.holder_waited++;
  if (next && next != seen.last) {
    if (!seen.next_holders++) stack_of(next, seen.next_holder);
    seen.last = next;
  }
}
static void profile_wait(void) {
  uintptr_t lock = main_wants;
  if (!lock) return;
  uint32_t port = holder_of(lock);
  uintptr_t second = wanted_by(port);
  if (main_wants != lock) return;
  S->wait_looks++;
  if (!port) return;
  S->holder_known++;
  if (!second) {
    thread_basic_info_data_t info;
    mach_msg_type_number_t count = THREAD_BASIC_INFO_COUNT;
    if (!thread_info(port, THREAD_BASIC_INFO, (thread_info_t)&info, &count)) S->holder_running += info.run_state == TH_STATE_RUNNING;
    return;
  }
  S->holder_waited++;
  for (int i = 0; i < OTHERS; i++) {
    if (S->others[i].lock && S->others[i].lock != second) continue;
    if (!S->others[i].frames[5] && !stack_of(port, S->others[i].frames)) return;
    S->others[i].lock = second;
    S->others[i].looks++;
    return;
  }
}
static void *watch(void *main_port) {
  pthread_setname_np("fault-trace");
  pthread_set_qos_class_self_np(QOS_CLASS_USER_INTERACTIVE, 0);
  thread_t thread = (thread_t)(uintptr_t)main_port;
  for (int quick = 0, turn = 0;; turn++) {
    usleep(quick ? 2000 : 4000);
    uint64_t since = S->running_since;
    if (!quick || turn % 2) profile_wait(); // every 4 ms either way
    quick = since && now() - since > 10000;
    if (!quick) continue;
    look_at_holder(since);
    if (sampled_for == since || now() - since < S->slow_ms * 500) continue;
    if (stack_of(thread, sampled) && S->running_since == since) sampled_for = since;
  }
  return NULL;
}

__attribute__((constructor)) static void start(void) {
  const char *path = getenv("FAULTS_TRACE"), *tick = getenv("FAULTS_TICK"), *slow = getenv("FAULTS_SLOW_MS");
  uint64_t take = 0, run = 0;
  if (!path || !tick) return;
  char *rest;
  take = strtoull(tick, &rest, 16);
  run = strtoull(rest + 1, NULL, 16);
  const char *want = getenv("FAULTS_EVENTS");
  struct stat size;
  int fd = open(path, O_RDWR | O_CLOEXEC);
  if (fd < 0 || fstat(fd, &size)) return;
  Shared *shared = mmap(NULL, size.st_size, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
  close(fd);
  if (shared == MAP_FAILED) return;
  // Libraries that were inserted, such as this one, come before the program in dyld's list (macOS 26.7.1).
  for (uint32_t i = 0; i < _dyld_image_count(); i++)
    if (_dyld_get_image_header(i)->filetype == MH_EXECUTE) shared->slide = _dyld_get_image_vmaddr_slide(i);
  shared->slow_ms = slow ? strtoull(slow, NULL, 10) : 50;
  shared->event_room = (size.st_size - sizeof *shared) / sizeof(Event);
  take_task = take + shared->slide;
  run_task = run + shared->slide;
  events = want && *want == '1';
  S = shared;
  pthread_t thread;
  pthread_create(&thread, NULL, watch, (void *)(uintptr_t)mach_thread_self());
  // The programs in the panes must not load this.
  unsetenv("DYLD_INSERT_LIBRARIES");
  S->ready = 1;
}

#define REPLACE(mine, theirs) {(const void *)mine, (const void *)theirs}
__attribute__((used, section("__DATA,__interpose"))) static const struct { const void *mine, *theirs; } table[] = {
    REPLACE(on_lock, pthread_mutex_lock), REPLACE(on_condition, pthread_cond_wait),
    REPLACE(on_park, dispatch_semaphore_wait), REPLACE(on_read, read),
    REPLACE(on_recv, recv), REPLACE(on_write, write), REPLACE(on_send, send), REPLACE(on_path, proc_pidpath),
    REPLACE(on_info, proc_pidinfo), REPLACE(on_clock, clock_gettime), REPLACE(on_fork, fork), REPLACE(on_exec, execvp)};
