/* Test the exact production fence without FFmpeg or an X11 server. Synthetic
   clocks cover boundary arithmetic; exec children use real CLOCK_BOOTTIME and
   the original parent's sealed memfd. No pixel/scanout evidence is inferred. */
#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif
#include <assert.h>
#include <errno.h>
#include <poll.h>
#include <sys/wait.h>
#include <time.h>
#include "../src/linux_observation.h"

static int observation_clock(clockid_t clock, struct timespec *out);
#define clock_gettime observation_clock
#include "../src/linux_observation.c"
#undef clock_gettime

static int clock_mode;
static uint64_t clock_ns;
static FrObservationOwner *narrow_during_sample;

static int observation_clock(clockid_t clock, struct timespec *out) {
    if (!clock_mode) return clock_gettime(clock, out);
    assert(clock == CLOCK_BOOTTIME);
    if (clock_mode == 2) return -1;
    out->tv_sec = (time_t)(clock_ns / UINT64_C(1000000000));
    out->tv_nsec = (long)(clock_ns % UINT64_C(1000000000));
    if (clock_mode == 3) out->tv_sec = -1;
    if (clock_mode == 4) out->tv_nsec = 1000000000L;
    if (clock_mode == 5)
        out->tv_sec = (time_t)(UINT64_MAX / UINT64_C(1000000000) + 1);
    if (narrow_during_sample) {
        atomic_store(&narrow_during_sample->page->until_ns, clock_ns);
        narrow_during_sample = NULL;
    }
    return 0;
}

static FrObservationOwner *new_owner(uint64_t at, uint64_t until) {
    FrObservationOwner *owner = NULL;
    uint64_t before;
    assert(fr_observation_owner_new(&owner));
    assert(fr_observation_sample(&before));
    assert(fr_observation_publish(owner, before, at, until));
    return owner;
}

static void projection_preserves_original_exclusive_deadline(void) {
    clock_mode = 1;
    clock_ns = 1000000;
    FrObservationOwner *owner = new_owner(1000, 2000);
    /* The original sample is floor-quantized: remove its final microsecond. */
    assert(owner->native_until == 1999000);
    clock_ns += 100;
    assert(fr_observation_publish(owner, clock_ns, 1000, 2000));
    assert(owner->native_until == 1999000);
    clock_ns += 100;
    assert(fr_observation_publish(owner, clock_ns, 1000, 3000));
    assert(owner->native_until == 2999200);
    clock_ns += 100;
    assert(fr_observation_publish(owner, clock_ns, 1000, 1500));
    assert(owner->native_until == 1499300);
    clock_ns = owner->native_until;
    assert(!fr_observation_publish(owner, clock_ns, 1000, 10000));
    assert(atomic_load(&owner->page->stopped));
    assert(!fr_observation_publish(owner, clock_ns, 1000, UINT64_MAX));
    assert(fr_observation_duplicate(owner) == -1);
    fr_observation_owner_free(owner);
}

static void clock_and_projection_failures_are_terminal(void) {
    for (int mode = 0; mode < 9; mode++) {
        clock_mode = 1;
        clock_ns = 1000000;
        FrObservationOwner *owner = new_owner(1000, 2000);
        uint64_t before = clock_ns, at = 1000, until = 3000;
        switch (mode) {
        case 0: clock_mode = 2; break;
        case 1: clock_ns--; before = clock_ns; break;
        case 2: before--; clock_ns++; break;
        case 3: before++; break;
        case 4: at = 0; until = UINT64_MAX; break;
        case 5: until = at; break;
        case 6: until = at + 1; break;
        case 7: clock_mode = 5; break;
        default:
            /* A newer confirmed bound cannot hide original-clock rollback,
               even while the independent native clock advances normally. */
            clock_ns++;
            before = clock_ns;
            at--;
            break;
        }
        assert(!fr_observation_publish(owner, before, at, until));
        assert(atomic_load(&owner->page->stopped));
        clock_mode = 1;
        clock_ns = 1000001;
        assert(!fr_observation_publish(owner, clock_ns, 1000, 4000));
        fr_observation_owner_free(owner);
    }
    for (clock_mode = 2; clock_mode <= 5; clock_mode++) {
        uint64_t sample;
        assert(!fr_observation_sample(&sample));
    }
    clock_mode = 1;
    clock_ns = UINT64_MAX - 500;
    FrObservationOwner *overflow = NULL;
    assert(fr_observation_owner_new(&overflow));
    assert(!fr_observation_publish(overflow, clock_ns, 0, 2));
    assert(atomic_load(&overflow->page->stopped));
    fr_observation_owner_free(overflow);
}

static void readers_recheck_narrowing_and_never_revive(void) {
    for (int mode = 0; mode < 4; mode++) {
        clock_mode = 1;
        clock_ns = 1000000;
        FrObservationOwner *owner = new_owner(1000, 2000);
        FrObservationReader reader = {.page = owner->page};
        clock_ns = owner->native_until - 1;
        assert(fr_observation_check(&reader));
        switch (mode) {
        case 0: clock_ns++; break;
        case 1: clock_ns--; break;
        case 2: clock_mode = 2; break;
        default: narrow_during_sample = owner; break;
        }
        assert(!fr_observation_check(&reader));
        assert(reader.terminal);
        clock_mode = 1;
        atomic_store(&owner->page->until_ns, clock_ns + 1000000000);
        assert(!fr_observation_check(&reader));
        assert(fr_observation_wait_ms(&reader) == -1);
        fr_observation_owner_free(owner);
    }
}

static void send_byte(int descriptor, char value) {
    assert(write(descriptor, &value, 1) == 1);
}

static char receive_byte(int descriptor) {
    char value;
    assert(read(descriptor, &value, 1) == 1);
    return value;
}

static void reader_process(int descriptor, int commands, int results, int mode) {
    alarm(10);
    FrObservationReader *reader = NULL;
    uint32_t parent = (uint32_t)getppid();
    assert(!fr_observation_reader_new((uint32_t)getpid(), (uint32_t)descriptor, &reader));
    assert(fr_observation_reader_new(parent, (uint32_t)descriptor, &reader));
    assert(fr_observation_check(reader));
    int wait = fr_observation_wait_ms(reader);
    assert(wait > 0 && wait <= 20);

    char path[80];
    snprintf(path, sizeof(path), "/proc/%u/fd/%u", parent, (unsigned)descriptor);
    int writer = open(path, O_RDWR | O_CLOEXEC);
    assert(writer >= 0);
    errno = 0;
    assert(pwrite(writer, "x", 1, 0) == -1 && errno == EPERM);
    errno = 0;
    assert(mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, writer, 0) == MAP_FAILED);
    assert(errno == EPERM);
    errno = 0;
    assert(ftruncate(writer, 8192) == -1 && errno == EPERM);
    errno = 0;
    assert(mprotect((void *)reader->page, 4096, PROT_READ | PROT_WRITE) == -1);
    assert(errno == EACCES);
    close(writer);

    send_byte(results, 'R');
    assert(receive_byte(commands) == 'S');
    if (mode == 1) {
        /* An idle child expires on its own native clock with no new work or
           session/network turn. The parent narrowed its real published bound. */
        while ((wait = fr_observation_wait_ms(reader)) >= 0)
            assert(poll(NULL, 0, wait) == 0);
    }
    assert(!fr_observation_check(reader));
    assert(fr_observation_wait_ms(reader) == -1);
    send_byte(results, 'T');
    assert(receive_byte(commands) == 'L');
    assert(!fr_observation_check(reader));
    fr_observation_reader_free(reader);
    _exit(0);
}

static void exec_reader_retains_only_the_original_mapping(const char *executable, int mode) {
    clock_mode = 0;
    FrObservationOwner *owner = new_owner(1000, 5001000);
    int descriptor = fr_observation_duplicate(owner), commands[2], results[2];
    assert(descriptor >= 3 && (fcntl(descriptor, F_GETFD) & FD_CLOEXEC));
    assert(pipe(commands) == 0 && pipe(results) == 0);
    pid_t child = fork();
    assert(child >= 0);
    if (!child) {
        close(commands[1]);
        close(results[0]);
        char fd_arg[24], command_arg[24], result_arg[24], mode_arg[24];
        snprintf(fd_arg, sizeof(fd_arg), "%d", descriptor);
        snprintf(command_arg, sizeof(command_arg), "%d", commands[0]);
        snprintf(result_arg, sizeof(result_arg), "%d", results[1]);
        snprintf(mode_arg, sizeof(mode_arg), "%d", mode);
        /* exec drops the inherited writable mapping and CLOEXEC descriptors. */
        execl(executable, executable, fd_arg, command_arg, result_arg, mode_arg, (char *)NULL);
        _exit(127);
    }
    close(commands[0]);
    close(results[1]);
    assert(receive_byte(results[0]) == 'R');
    if (mode == 0) {
        fr_observation_stop(owner);
    } else if (mode == 1) {
        uint64_t before;
        assert(fr_observation_sample(&before));
        assert(fr_observation_publish(owner, before, 1000, 51001));
    } else {
        fr_observation_owner_free(owner);
        owner = NULL;
    }
    close(descriptor);
    send_byte(commands[1], 'S');
    assert(receive_byte(results[0]) == 'T');
    if (owner) {
        /* Even a test-forced later page deadline cannot revive a terminal
           reader. Production publication itself refuses an expired owner. */
        uint64_t now;
        assert(fr_observation_sample(&now));
        atomic_store(&owner->page->until_ns, now + 1000000000);
    }
    send_byte(commands[1], 'L');
    int status;
    assert(waitpid(child, &status, 0) == child);
    assert(WIFEXITED(status) && WEXITSTATUS(status) == 0);
    if (owner) fr_observation_owner_free(owner);
    close(commands[1]);
    close(results[0]);
}

int main(int argc, char **argv) {
    alarm(20);
    if (argc == 5)
        reader_process(atoi(argv[1]), atoi(argv[2]), atoi(argv[3]), atoi(argv[4]));
    assert(argc == 1);
    projection_preserves_original_exclusive_deadline();
    clock_and_projection_failures_are_terminal();
    readers_recheck_narrowing_and_never_revive();
    for (int mode = 0; mode < 3; mode++)
        exec_reader_retains_only_the_original_mapping(argv[0], mode);
    puts("Linux observation production fence: clock bounds, seals, exec isolation and terminal expiry passed");
    return 0;
}
