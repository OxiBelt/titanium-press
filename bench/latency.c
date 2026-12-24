/* Only for the experiment: how long a cache line takes from one processor to
 * another and back, for each pair, in ns. The least of some tries.
 *
 *   cc -O2 -pthread latency.c -o latency && ./latency
 */
#define _GNU_SOURCE
#include <pthread.h>
#include <sched.h>
#include <stdatomic.h>
#include <stdio.h>
#include <time.h>
#include <unistd.h>

enum { TRIPS = 1000, TRIES = 5 };

static _Alignas(256) atomic_int turn;
static _Alignas(256) int partner;

static void pin(int cpu) {
  cpu_set_t set;
  CPU_ZERO(&set);
  CPU_SET(cpu, &set);
  sched_setaffinity(0, sizeof set, &set);
}

static void *answer(void *unused) {
  (void)unused;
  pin(partner);
  for (int i = 0; i < TRIPS * TRIES + 1; i++) {
    while (atomic_load_explicit(&turn, memory_order_acquire) != 1)
      __builtin_ia32_pause();
    atomic_store_explicit(&turn, 0, memory_order_release);
  }
  return NULL;
}

static void trip(void) {
  atomic_store_explicit(&turn, 1, memory_order_release);
  while (atomic_load_explicit(&turn, memory_order_acquire) != 0)
    __builtin_ia32_pause();
}

static double now(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return t.tv_sec * 1e9 + t.tv_nsec;
}

int main(void) {
  int count = (int)sysconf(_SC_NPROCESSORS_ONLN);
  printf("   ");
  for (int b = 0; b < count; b++) printf("%4d", b);
  puts("");
  for (int a = 0; a < count; a++) {
    printf("%2d ", a);
    for (int b = 0; b < count; b++) {
      if (b == a) {
        printf("   -");
        continue;
      }
      pthread_t thread;
      pin(a);
      partner = b;
      pthread_create(&thread, NULL, answer, NULL);
      trip();
      double best = 1e18;
      for (int i = 0; i < TRIES; i++) {
        double start = now();
        for (int j = 0; j < TRIPS; j++) trip();
        double time = (now() - start) / TRIPS;
        if (time < best) best = time;
      }
      pthread_join(thread, NULL);
      printf("%4.0f", best);
    }
    puts("");
  }
  return 0;
}
