#ifndef FR_IOS_AUDIO_POLICY_H
#define FR_IOS_AUDIO_POLICY_H
#include "macos_audio_clock.h"

// The Audio Session reports seconds at its actual route rate. Round hardware
// latency/buffer frames upwards; the shared queue bound adds its own 5 ms lead
// and reserves the negotiated PCM interval, including drift correction.
static inline bool fr_ios_audio_lead(double rate, double io_duration,
                                      double output_latency, uint32_t largest_frames,
                                      uint64_t *out) {
    if (!isfinite(rate) || rate < 8000 || rate > 384000 ||
        !isfinite(io_duration) || io_duration <= 0 || io_duration > 0.1 ||
        !isfinite(output_latency) || output_latency < 0 || output_latency > 0.1)
        return false;
    double frames = ceil((io_duration + output_latency) * rate);
    if (!isfinite(frames) || frames < 1 || frames > 76800) return false;
    return fr_audio_output_lead((uint64_t)frames, rate, largest_frames, out);
}
#endif
