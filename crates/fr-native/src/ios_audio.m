// iOS Audio Queue output only. The existing Rust worker owns native calls;
// libopus/PLC and shared jitter/drift stay in Rust's bounded playback owner.
#import <AudioToolbox/AudioToolbox.h>
#import <AVFAudio/AVFAudio.h>
#import <UIKit/UIKit.h>
#include <mach/mach_time.h>
#include "ios_audio_policy.h"
#include <stdatomic.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <math.h>

enum {
    FR_AUDIO_OK = 0, FR_AUDIO_PENDING = 1,
    FR_AUDIO_CONFIG = -1, FR_AUDIO_UNAVAILABLE = -2,
    FR_AUDIO_ALLOC = -3, FR_AUDIO_CLOCK = -4,
    FR_AUDIO_CHANGED = -5, FR_AUDIO_BOUNDS = -6,
    FR_AUDIO_BUSY = -7, FR_AUDIO_NATIVE = -8,
    FR_AUDIO_DENIED = -9, FR_AUDIO_UNKNOWN = -10,
    FR_AUDIO_CLOSED = -11, FR_AUDIO_SELECTION = -12
};
#define FR_AUDIO_BUFFERS 3
#define FR_AUDIO_MAX_OWNERS 1
#define FR_AUDIO_NOTIFICATIONS 5

@interface FrIosAudioFence : NSObject {
@public
    atomic_bool invalid;
}
@end
@implementation FrIosAudioFence
- (instancetype)init {
    self = [super init];
    if (self) atomic_init(&invalid, false);
    return self;
}
@end

typedef struct {
    uint64_t samples;
    uint64_t lead;
} FrAudioClock;

typedef struct {
    AudioQueueRef queue;
    AudioQueueTimelineRef timeline;
    CFTypeRef fence;
    CFTypeRef observers[FR_AUDIO_NOTIFICATIONS];
    bool activated;
    char uid[256];
    double device_rate;
    double io_duration;
    double output_latency;
    NSInteger output_channels;
    mach_timebase_info_data_t timebase;
    FrAudioSleepOffset original_sleep_offset;
    uint32_t channels;
    uint32_t largest_frames;
    uint64_t lead;
    uint64_t submitted_end;
    AudioQueueBufferRef buffers[FR_AUDIO_BUFFERS];
    atomic_bool busy[FR_AUDIO_BUFFERS];
    atomic_bool closed;
} FrAudioOutput;

// A queue/session with unknown disposal poisons this sole native slot. The
// Rust worker independently retains its original completion witness.
static atomic_uint owners = 0;

static bool sleep_offset(FrAudioOutput *owner, FrAudioSleepOffset *out) {
    uint64_t before = mach_continuous_time();
    uint64_t awake = mach_absolute_time();
    uint64_t after = mach_continuous_time();
    return fr_audio_sleep_offset(before, awake, after,
        owner->timebase.numer, owner->timebase.denom, out);
}
static bool sleep_unchanged(FrAudioOutput *owner) {
    FrAudioSleepOffset current;
    return sleep_offset(owner, &current) &&
           fr_audio_sleep_unchanged(owner->original_sleep_offset, current);
}
static bool route_invalid(FrAudioOutput *owner) {
    FrIosAudioFence *fence = (__bridge FrIosAudioFence *)owner->fence;
    return !fence || atomic_load_explicit(&fence->invalid, memory_order_acquire);
}
static int device_properties(FrAudioOutput *owner, bool initial) {
    if (route_invalid(owner)) return FR_AUDIO_CHANGED;
    AVAudioSession *session = [AVAudioSession sharedInstance];
    NSArray<AVAudioSessionPortDescription *> *outputs = session.currentRoute.outputs;
    if (outputs.count != 1 || ![session.category isEqualToString:AVAudioSessionCategoryPlayback] ||
        ![session.mode isEqualToString:AVAudioSessionModeDefault]) return FR_AUDIO_UNAVAILABLE;
    NSString *uid = outputs[0].UID;
    char route_uid[256] = {0};
    if (!uid || ![uid getCString:route_uid maxLength:sizeof route_uid encoding:NSUTF8StringEncoding] ||
        route_uid[0] == 0 ||
        [uid lengthOfBytesUsingEncoding:NSUTF8StringEncoding] != strlen(route_uid))
        return FR_AUDIO_UNAVAILABLE;
    double rate = session.sampleRate;
    double duration = session.IOBufferDuration;
    double latency = session.outputLatency;
    NSInteger channels = session.outputNumberOfChannels;
    uint64_t lead = 0;
    if (channels < 1 || channels > 32 ||
        !fr_ios_audio_lead(rate, duration, latency, owner->largest_frames, &lead))
        return FR_AUDIO_BOUNDS;
    if (!initial && (strcmp(owner->uid, route_uid) != 0 || owner->device_rate != rate ||
        owner->io_duration != duration || owner->output_latency != latency ||
        owner->output_channels != channels || owner->lead != lead)) return FR_AUDIO_CHANGED;
    if (route_invalid(owner)) return FR_AUDIO_CHANGED;
    if (initial) {
        memcpy(owner->uid, route_uid, sizeof route_uid);
        owner->device_rate = rate;
        owner->io_duration = duration;
        owner->output_latency = latency;
        owner->output_channels = channels;
        owner->lead = lead;
    }
    return FR_AUDIO_OK;
}

static void released(void *context, AudioQueueRef queue, AudioQueueBufferRef buffer) {
    FrAudioOutput *owner = context;
    (void)queue;
    for (unsigned i = 0; i < FR_AUDIO_BUFFERS; ++i) {
        if (owner->buffers[i] == buffer) {
            // Audio Queue acquired the contents; it no longer borrows this
            // allocation. No audio, allocation, lock or application callback.
            memset(buffer->mAudioData, 0, buffer->mAudioDataBytesCapacity);
            atomic_store_explicit(&owner->busy[i], false, memory_order_release);
            return;
        }
    }
}

// On failure the state stays allocated because callbacks may still refer to it.
// Rust retains a false retirement witness and never retries an ambiguous native
// disposal; a subsequent owner cannot reuse this quarantined state.
static int destroy_impl(void *handle) {
    FrAudioOutput *owner = handle;
    if (!owner) return FR_AUDIO_OK;
    atomic_store_explicit(&owner->closed, true, memory_order_release);
    if (owner->queue) {
        // Both calls affect only this stream. Stop is immediate, never a drain
        // of obsolete sound; Dispose(true) joins the native callback lifetime.
        (void)AudioQueueSetParameter(owner->queue, kAudioQueueParam_Volume, 0);
        (void)AudioQueueStop(owner->queue, true);
        // Disposing the queue also disposes its timelines. A separate timeline
        // failure must never prevent retiring the queue and its callbacks.
        if (AudioQueueDispose(owner->queue, true) != noErr) return FR_AUDIO_NATIVE;
        owner->queue = NULL;
        owner->timeline = NULL;
    }
    for (unsigned i = 0; i < FR_AUDIO_NOTIFICATIONS; ++i) {
        if (owner->observers[i]) {
            [[NSNotificationCenter defaultCenter] removeObserver:(__bridge id)owner->observers[i]];
            CFRelease(owner->observers[i]);
        }
    }
    if (owner->fence) CFRelease(owner->fence);
    if (owner->activated && ![[AVAudioSession sharedInstance]
            setActive:NO withOptions:AVAudioSessionSetActiveOptionNotifyOthersOnDeactivation error:NULL]) {
        // Queue callbacks are gone, but the shared Audio Session was not
        // released. Retain the original owner credit and refuse replacement.
        free(owner);
        return FR_AUDIO_NATIVE;
    }
    free(owner);
    atomic_fetch_sub_explicit(&owners, 1, memory_order_acq_rel);
    return FR_AUDIO_OK;
}

static int create_impl(const char *requested_uid, uint32_t channels,
                          uint32_t largest_frames, void **out) {
    if (!out) return FR_AUDIO_CONFIG;
    *out = NULL;
    if (requested_uid) return FR_AUDIO_SELECTION;
    if ((channels != 1 && channels != 2) ||
        (largest_frames != FR_AUDIO_MAX_10MS_FRAMES && largest_frames != FR_AUDIO_MAX_20MS_FRAMES)) return FR_AUDIO_CONFIG;
    unsigned count = atomic_load_explicit(&owners, memory_order_acquire);
    do {
        if (count >= FR_AUDIO_MAX_OWNERS) return FR_AUDIO_BUSY;
    } while (!atomic_compare_exchange_weak_explicit(&owners, &count, count + 1,
                 memory_order_acq_rel, memory_order_acquire));
    FrAudioOutput *owner = calloc(1, sizeof *owner);
    if (!owner) {
        atomic_fetch_sub_explicit(&owners, 1, memory_order_acq_rel);
        return FR_AUDIO_ALLOC;
    }
    atomic_init(&owner->closed, false);
    for (unsigned i = 0; i < FR_AUDIO_BUFFERS; ++i) atomic_init(&owner->busy[i], false);
    *out = owner; // caller owns cleanup even if a later native call fails
    if (mach_timebase_info(&owner->timebase) != KERN_SUCCESS ||
        !sleep_offset(owner, &owner->original_sleep_offset)) return FR_AUDIO_CLOCK;
    owner->channels = channels;
    owner->largest_frames = largest_frames;
    AVAudioSession *session = [AVAudioSession sharedInstance];
    if (![session setCategory:AVAudioSessionCategoryPlayback mode:AVAudioSessionModeDefault
                     options:0 error:NULL] ||
        ![session setPreferredSampleRate:48000 error:NULL] ||
        ![session setPreferredIOBufferDuration:0.005 error:NULL]) return FR_AUDIO_UNAVAILABLE;
    // Even failed activation may have changed the process audio session.
    // Its original owner must deactivate before cleanup can be called complete.
    owner->activated = true;
    if (![session setActive:YES error:NULL]) return FR_AUDIO_UNAVAILABLE;
    FrIosAudioFence *fence = [[FrIosAudioFence alloc] init];
    if (!fence) return FR_AUDIO_ALLOC;
    owner->fence = CFBridgingRetain(fence);
    // Each observer owns only this negative gate. In-flight notification
    // blocks retain it independently; none can reach a freed queue/owner.
    NSArray<NSNotificationName> *names = @[
        AVAudioSessionRouteChangeNotification, AVAudioSessionInterruptionNotification,
        AVAudioSessionMediaServicesWereLostNotification, AVAudioSessionMediaServicesWereResetNotification,
        UIApplicationWillResignActiveNotification,
    ];
    for (unsigned i = 0; i < FR_AUDIO_NOTIFICATIONS; ++i) {
        id token = [[NSNotificationCenter defaultCenter] addObserverForName:names[i]
            object:nil queue:nil usingBlock:^(NSNotification *notification) {
                (void)notification;
                atomic_store_explicit(&fence->invalid, true, memory_order_release);
            }];
        if (!token) return FR_AUDIO_ALLOC;
        owner->observers[i] = CFBridgingRetain(token);
    }
    int checked = device_properties(owner, true);
    if (checked != FR_AUDIO_OK) return checked;
    AudioStreamBasicDescription format = {0};
    format.mSampleRate = 48000;
    format.mFormatID = kAudioFormatLinearPCM;
    format.mFormatFlags = kAudioFormatFlagIsSignedInteger | kAudioFormatFlagIsPacked |
                          kAudioFormatFlagsNativeEndian;
    format.mBytesPerPacket = channels * sizeof(int16_t);
    format.mFramesPerPacket = 1;
    format.mBytesPerFrame = channels * sizeof(int16_t);
    format.mChannelsPerFrame = channels;
    format.mBitsPerChannel = 16;
    if (AudioQueueNewOutput(&format, released, owner, NULL, NULL, 0, &owner->queue) != noErr ||
        !owner->queue) return FR_AUDIO_UNAVAILABLE;
    if (AudioQueueCreateTimeline(owner->queue, &owner->timeline) != noErr)
        return FR_AUDIO_UNAVAILABLE;
    uint32_t buffer_bytes = largest_frames * channels * sizeof(int16_t);
    for (unsigned i = 0; i < FR_AUDIO_BUFFERS; ++i) {
        if (AudioQueueAllocateBuffer(owner->queue, buffer_bytes, &owner->buffers[i]) != noErr ||
            !owner->buffers[i]) return FR_AUDIO_ALLOC;
    }
    // Silent startup only, enough to exercise the real queue clock. Never count
    // this as remote PCM submission, a configured decoder, or observed sound.
    AudioQueueBufferRef silence = owner->buffers[0];
    silence->mAudioDataByteSize = 240 * channels * sizeof(int16_t);
    memset(silence->mAudioData, 0, silence->mAudioDataByteSize);
    atomic_store_explicit(&owner->busy[0], true, memory_order_release);
    if (AudioQueueEnqueueBuffer(owner->queue, silence, 0, NULL) != noErr ||
        AudioQueueStart(owner->queue, NULL) != noErr) return FR_AUDIO_UNAVAILABLE;
    owner->submitted_end = 240;
    return FR_AUDIO_OK;
}

static int clock_impl(void *handle, FrAudioClock *out) {
    FrAudioOutput *owner = handle;
    if (!owner || !out || atomic_load_explicit(&owner->closed, memory_order_acquire))
        return FR_AUDIO_CLOSED;
    int checked = device_properties(owner, false);
    if (checked != FR_AUDIO_OK) return checked;
    UInt32 running = 0, size = sizeof running;
    if (AudioQueueGetProperty(owner->queue, kAudioQueueProperty_IsRunning, &running, &size) != noErr ||
        size != sizeof running) return FR_AUDIO_NATIVE;
    if (!running) return FR_AUDIO_PENDING;
    AudioTimeStamp time = {0};
    Boolean discontinuity = false;
    if (AudioQueueGetCurrentTime(owner->queue, owner->timeline, &time, &discontinuity) != noErr ||
        discontinuity || !(time.mFlags & kAudioTimeStampSampleTimeValid) ||
        !isfinite(time.mSampleTime) || time.mSampleTime < 0 || time.mSampleTime >= 9007199254740992.0)
        return FR_AUDIO_CLOCK;
    if (!sleep_unchanged(owner)) return FR_AUDIO_CHANGED;
    out->samples = (uint64_t)floor(time.mSampleTime);
    out->lead = owner->lead;
    return FR_AUDIO_OK;
}

typedef int (*FrAudioPermission)(void *context, uint64_t samples);

static int submit_impl(void *handle, const int16_t *pcm, uint32_t samples,
                          uint64_t start, uint64_t end,
                          FrAudioPermission permission, void *context) {
    FrAudioOutput *owner = handle;
    if (!owner || !pcm || !permission ||
        atomic_load_explicit(&owner->closed, memory_order_acquire)) return FR_AUDIO_CLOSED;
    if (samples == 0 || samples > owner->largest_frames || start > end || end - start != samples ||
        start < owner->submitted_end || end > UINT64_C(9007199254740992)) return FR_AUDIO_CONFIG;
    uint32_t bytes = samples * owner->channels * sizeof(int16_t);
    unsigned slot = FR_AUDIO_BUFFERS;
    for (unsigned i = 0; i < FR_AUDIO_BUFFERS; ++i) {
        bool expected = false;
        if (atomic_compare_exchange_strong_explicit(&owner->busy[i], &expected, true,
                memory_order_acq_rel, memory_order_acquire)) { slot = i; break; }
    }
    if (slot == FR_AUDIO_BUFFERS) return FR_AUDIO_BUSY;
    AudioQueueBufferRef buffer = owner->buffers[slot];
    memcpy(buffer->mAudioData, pcm, bytes);
    buffer->mAudioDataByteSize = bytes;
    FrAudioClock clock = {0};
    int checked = clock_impl(owner, &clock);
    if (checked == FR_AUDIO_OK &&
        (start < clock.samples || end < clock.samples || end - clock.samples > FR_AUDIO_QUEUE_FRAMES))
        checked = FR_AUDIO_BOUNDS;
    AudioTimeStamp requested = {0}, actual = {0};
    requested.mSampleTime = (Float64)start;
    requested.mFlags = kAudioTimeStampSampleTimeValid;
    // Final application gate, after preparation and native queue-clock work.
    // A bounded, negative-only sleep veto follows it: sleep inside the Rust
    // callback must not survive until UIKit's first post-wake event pump.
    if (checked == FR_AUDIO_OK && !permission(context, clock.samples)) checked = FR_AUDIO_DENIED;
    if (checked == FR_AUDIO_OK &&
        (!sleep_unchanged(owner) || route_invalid(owner))) checked = FR_AUDIO_CHANGED;
    if (checked != FR_AUDIO_OK) {
        memset(buffer->mAudioData, 0, bytes);
        atomic_store_explicit(&owner->busy[slot], false, memory_order_release);
        return checked;
    }
    if (AudioQueueEnqueueBufferWithParameters(owner->queue, buffer, 0, NULL, 0, 0, 0, NULL,
                                              &requested, &actual) != noErr)
        return FR_AUDIO_UNKNOWN;
    if (!(actual.mFlags & kAudioTimeStampSampleTimeValid) || !isfinite(actual.mSampleTime) ||
        actual.mSampleTime != requested.mSampleTime)
        return FR_AUDIO_UNKNOWN;
    owner->submitted_end = end;
    return FR_AUDIO_OK;
}

static int stop_impl(void *handle) {
    FrAudioOutput *owner = handle;
    if (!owner) return FR_AUDIO_OK;
    atomic_store_explicit(&owner->closed, true, memory_order_release);
    if (AudioQueueStop(owner->queue, true) != noErr || AudioQueueReset(owner->queue) != noErr)
        return FR_AUDIO_NATIVE;
    return FR_AUDIO_OK;
}

// Foreign worker threads have no UIKit run-loop autorelease pool. Bound all
// temporary Objective-C route objects to one call, including failure paths.
int fr_ios_audio_create(const char *uid, uint32_t channels, uint32_t largest, void **out) {
    @autoreleasepool { return create_impl(uid, channels, largest, out); }
}
int fr_ios_audio_clock(void *handle, FrAudioClock *out) {
    @autoreleasepool { return clock_impl(handle, out); }
}
int fr_ios_audio_submit(void *handle, const int16_t *pcm, uint32_t samples,
                        uint64_t start, uint64_t end,
                        FrAudioPermission permission, void *context) {
    @autoreleasepool { return submit_impl(handle, pcm, samples, start, end, permission, context); }
}
int fr_ios_audio_stop(void *handle) {
    @autoreleasepool { return stop_impl(handle); }
}
int fr_ios_audio_destroy(void *handle) {
    @autoreleasepool { return destroy_impl(handle); }
}
