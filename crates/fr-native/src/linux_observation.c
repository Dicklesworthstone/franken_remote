#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif
#include "linux_observation.h"
#include <stdatomic.h>
#include <stdint.h>
#include <stdlib.h>
#include <stdio.h>
#include <limits.h>
#include <time.h>
#include <unistd.h>
#include <fcntl.h>
#include <sys/mman.h>
#include <sys/stat.h>

/* Existing writable mappings survive FUTURE_WRITE; no child can create one,
   resize this page or remove its seals. Require kernel support, never fall back
   to a mutable file or a different authority/clock. */
#ifndef F_SEAL_FUTURE_WRITE
#define F_SEAL_FUTURE_WRITE 0x0010
#endif
enum { FR_OBSERVATION_BYTES=4096, FR_OBSERVATION_POLL_MS=20 };
#define FR_OBSERVATION_MAGIC UINT64_C(0x46524f4253303031)
#define FR_OBSERVATION_SEALS (F_SEAL_SEAL | F_SEAL_SHRINK | F_SEAL_GROW | F_SEAL_FUTURE_WRITE)
typedef struct {
    uint64_t magic;
    _Atomic uint64_t until_ns;
    _Atomic uint32_t stopped;
} FrObservationPage;
_Static_assert(sizeof(FrObservationPage)<=FR_OBSERVATION_BYTES,"observation page bound");
struct FrObservationOwner {
    int fd;
    FrObservationPage *page;
    /* One serialized publisher. Stop is independently atomic and never waits
       for the publisher, a codec, the session task or an Xlib connection. */
    uint64_t local_at, local_until, native_until, sampled_at;
};
struct FrObservationReader {
    const FrObservationPage *page;
    uint64_t sampled_at;
    int terminal;
};
int fr_observation_sample(uint64_t *out) {
    struct timespec now;
    if (!out || clock_gettime(CLOCK_BOOTTIME,&now)!=0 || now.tv_sec<0 ||
        now.tv_nsec<0 || now.tv_nsec>=1000000000L ||
        (uint64_t)now.tv_sec>(UINT64_MAX-(uint64_t)now.tv_nsec)/UINT64_C(1000000000))
        return 0;
    *out=(uint64_t)now.tv_sec*UINT64_C(1000000000)+(uint64_t)now.tv_nsec;
    return 1;
}
void fr_observation_stop(FrObservationOwner *owner) {
    if (owner && owner->page)
        atomic_store_explicit(&owner->page->stopped,1,memory_order_release);
}
void fr_observation_owner_free(FrObservationOwner *owner) {
    if (!owner) return;
    fr_observation_stop(owner);
    if (owner->page) munmap(owner->page,FR_OBSERVATION_BYTES);
    if (owner->fd>=0) close(owner->fd);
    free(owner);
}
int fr_observation_owner_new(FrObservationOwner **out) {
    if (!out) return 0;
    *out=NULL;
    FrObservationOwner *owner=calloc(1,sizeof(*owner));
    if (!owner) return 0;
    owner->fd=memfd_create("fr-observation",MFD_CLOEXEC|MFD_ALLOW_SEALING);
    if (owner->fd<0) { fr_observation_owner_free(owner); return 0; }
    /* Reserve backing pages now; a read-only child cannot recover from SIGBUS
       in a late authority check. This is one fixed bounded allocation. */
    if (ftruncate(owner->fd,FR_OBSERVATION_BYTES)!=0 ||
        fallocate(owner->fd,0,0,FR_OBSERVATION_BYTES)!=0) {
        fr_observation_owner_free(owner); return 0;
    }
    void *page=mmap(NULL,FR_OBSERVATION_BYTES,PROT_READ|PROT_WRITE,MAP_SHARED,owner->fd,0);
    if (page==MAP_FAILED) { fr_observation_owner_free(owner); return 0; }
    owner->page=page;
    owner->page->magic=FR_OBSERVATION_MAGIC;
    atomic_init(&owner->page->until_ns,0);
    atomic_init(&owner->page->stopped,0);
    if (!atomic_is_lock_free(&owner->page->until_ns) ||
        !atomic_is_lock_free(&owner->page->stopped) ||
        fcntl(owner->fd,F_ADD_SEALS,FR_OBSERVATION_SEALS)!=0) {
        fr_observation_owner_free(owner); return 0;
    }
    *out=owner; return 1;
}
int fr_observation_publish(FrObservationOwner *owner,uint64_t before,
                           uint64_t at,uint64_t until) {
    uint64_t now,remaining,candidate;
    if (!owner || !owner->page) return 0;
    if (atomic_load_explicit(&owner->page->stopped,memory_order_acquire)) return 0;
    if (!fr_observation_sample(&now) || before<owner->sampled_at || before>now ||
        now<owner->sampled_at || until<=at || until-at<=1 ||
        (owner->native_until && at<owner->local_at) ||
        (owner->native_until && now>=owner->native_until))
        goto stopped;
    /* Original samples are floor-quantized microseconds. Remove one source
       precision unit so projection cannot gain the discarded fraction. */
    remaining=until-at-1;
    if (remaining>UINT64_MAX/1000 || before>UINT64_MAX-remaining*1000)
        goto stopped;
    candidate=before+remaining*1000;
    /* Re-reading the same original deadline must never mint another lifetime.
       Clock sampling/queue delay may only make this projection more conservative. */
    if (owner->native_until && until<=owner->local_until && candidate>owner->native_until)
        candidate=owner->native_until;
    if (candidate<=now) goto stopped;
    owner->sampled_at=now;
    owner->local_at=at;
    owner->local_until=until;
    owner->native_until=candidate;
    atomic_store_explicit(&owner->page->until_ns,candidate,memory_order_release);
    return !atomic_load_explicit(&owner->page->stopped,memory_order_acquire);
stopped:
    fr_observation_stop(owner); return 0;
}
int fr_observation_duplicate(const FrObservationOwner *owner) {
    if (!owner || !owner->page ||
        atomic_load_explicit(&owner->page->stopped,memory_order_acquire)) return -1;
    return fcntl(owner->fd,F_DUPFD_CLOEXEC,3);
}
void fr_observation_reader_free(FrObservationReader *reader) {
    if (!reader) return;
    if (reader->page) munmap((void *)reader->page,FR_OBSERVATION_BYTES);
    free(reader);
}
int fr_observation_reader_new(uint32_t parent,uint32_t descriptor,
                              FrObservationReader **out) {
    if (!out) return 0;
    *out=NULL;
    if (!parent || parent>INT_MAX || descriptor>INT_MAX ||
        getppid()!=(pid_t)parent) return 0;
    char path[80];
    int length=snprintf(path,sizeof(path),"/proc/%u/fd/%u",parent,descriptor);
    if (length<0 || (size_t)length>=sizeof(path)) return 0;
    int fd=open(path,O_RDONLY|O_CLOEXEC);
    if (fd<0) return 0;
    struct stat info;
    int seals=fcntl(fd,F_GET_SEALS);
    if (fstat(fd,&info)!=0 || !S_ISREG(info.st_mode) ||
        info.st_size!=FR_OBSERVATION_BYTES || info.st_uid!=geteuid() ||
        seals<0 || (seals&FR_OBSERVATION_SEALS)!=FR_OBSERVATION_SEALS ||
        getppid()!=(pid_t)parent) {
        close(fd); return 0;
    }
    void *page=mmap(NULL,FR_OBSERVATION_BYTES,PROT_READ,MAP_SHARED,fd,0);
    close(fd);
    if (page==MAP_FAILED) return 0;
    FrObservationReader *reader=calloc(1,sizeof(*reader));
    if (!reader) { munmap(page,FR_OBSERVATION_BYTES); return 0; }
    reader->page=page;
    if (reader->page->magic!=FR_OBSERVATION_MAGIC ||
        !atomic_is_lock_free(&reader->page->until_ns) ||
        !atomic_is_lock_free(&reader->page->stopped) ||
        getppid()!=(pid_t)parent || !fr_observation_check(reader)) {
        fr_observation_reader_free(reader); return 0;
    }
    *out=reader; return 1;
}
static int fr_observation_remaining(FrObservationReader *reader,uint64_t *remaining) {
    uint64_t now,until;
    if (!reader || reader->terminal || !reader->page) return 0;
    if (atomic_load_explicit(&reader->page->stopped,memory_order_acquire) ||
        !fr_observation_sample(&now) || now<reader->sampled_at)
        goto stopped;
    /* Publication may narrow while clock_gettime is preempted. Read the bound
       afterwards, and check revocation again before admitting the final use. */
    until=atomic_load_explicit(&reader->page->until_ns,memory_order_acquire);
    if (!until || now>=until ||
        atomic_load_explicit(&reader->page->stopped,memory_order_acquire))
        goto stopped;
    reader->sampled_at=now;
    *remaining=until-now; return 1;
stopped:
    reader->terminal=1; return 0;
}
int fr_observation_check(FrObservationReader *reader) {
    uint64_t remaining;
    return fr_observation_remaining(reader,&remaining);
}
int fr_observation_wait_ms(FrObservationReader *reader) {
    uint64_t remaining;
    if (!fr_observation_remaining(reader,&remaining)) return -1;
    if (remaining>=FR_OBSERVATION_POLL_MS*UINT64_C(1000000))
        return FR_OBSERVATION_POLL_MS;
    /* Ceiling division avoids busy spinning for the final sub-millisecond.
       The admission check after poll still uses the exact exclusive deadline. */
    return (int)((remaining+999999)/1000000);
}
