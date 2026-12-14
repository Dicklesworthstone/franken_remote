// Exact policy used by the iOS Audio Queue boundary. This does not simulate
// an Audio Session or claim on-device route/audibility evidence.
#include "../src/ios_audio_policy.h"
#include <assert.h>
#include <stdio.h>

static void real_route_rates_round_up(void) {
    uint64_t lead = 0;
    assert(fr_ios_audio_lead(48000, 0.005, 0.005, 481, &lead));
    assert(lead >= 720 && lead <= 721);
    assert(fr_ios_audio_lead(44100, 0.005, 0.005, 481, &lead));
    assert(lead >= 720 && lead <= 722);
    assert(fr_ios_audio_lead(96000, 0.005, 0.005, 481, &lead));
    assert(lead >= 720 && lead <= 721);
}
static void unknown_rate_never_invents_a_clock(void) {
    uint64_t lead = 999;
    double invalid[] = {0, -1, 7999, 384001, NAN, INFINITY, -INFINITY};
    for (unsigned i = 0; i < sizeof invalid / sizeof invalid[0]; ++i) {
        assert(!fr_ios_audio_lead(invalid[i], 0.005, 0.005, 481, &lead));
        assert(lead == 999);
    }
}
static void unknown_buffer_is_not_zero_latency(void) {
    uint64_t lead = 999;
    double invalid[] = {0, -0.001, 0.101, NAN, INFINITY};
    for (unsigned i = 0; i < sizeof invalid / sizeof invalid[0]; ++i) {
        assert(!fr_ios_audio_lead(48000, invalid[i], 0.005, 481, &lead));
        assert(lead == 999);
    }
}
static void malformed_latency_refuses_before_integer_conversion(void) {
    uint64_t lead = 999;
    double invalid[] = {-0.001, 0.101, NAN, INFINITY};
    for (unsigned i = 0; i < sizeof invalid / sizeof invalid[0]; ++i) {
        assert(!fr_ios_audio_lead(48000, 0.005, invalid[i], 481, &lead));
        assert(lead == 999);
    }
    assert(fr_ios_audio_lead(48000, 0.005, 0, 481, &lead));
}
static void latency_reserves_packet_and_drift(void) {
    uint64_t lead = 0;
    assert(fr_ios_audio_lead(48000, 0.005, 0.010, 481, &lead));
    assert(lead + 481 <= FR_AUDIO_QUEUE_FRAMES);
    assert(!fr_ios_audio_lead(48000, 0.005, 0.010, 961, &lead));
    assert(fr_ios_audio_lead(48000, 0.002, 0.002, 961, &lead));
    assert(lead + 961 <= FR_AUDIO_QUEUE_FRAMES);
}
static void high_latency_cannot_build_a_hidden_backlog(void) {
    uint64_t lead = 0;
    assert(!fr_ios_audio_lead(48000, 0.005, 0.05, 481, &lead));
    assert(!fr_ios_audio_lead(48000, 0.1, 0, 481, &lead));
}
static void only_bounded_packet_profiles_reach_output(void) {
    uint64_t lead = 0;
    uint32_t invalid[] = {0, 240, 480, 960, 1920, UINT32_MAX};
    for (unsigned i = 0; i < sizeof invalid / sizeof invalid[0]; ++i)
        assert(!fr_ios_audio_lead(48000, 0.005, 0.005, invalid[i], &lead));
    assert(!fr_ios_audio_lead(48000, 0.005, 0.005, 481, NULL));
}
static void small_latency_increases_are_not_rounded_down(void) {
    uint64_t before = 0, after = 0;
    assert(fr_ios_audio_lead(48000, 0.005, 0.005, 481, &before));
    assert(fr_ios_audio_lead(48000, 0.005, 0.005001, 481, &after));
    assert(after > before);
}
int main(void) {
    real_route_rates_round_up();
    unknown_rate_never_invents_a_clock();
    unknown_buffer_is_not_zero_latency();
    malformed_latency_refuses_before_integer_conversion();
    latency_reserves_packet_and_drift();
    high_latency_cannot_build_a_hidden_backlog();
    only_bounded_packet_profiles_reach_output();
    small_latency_increases_are_not_rounded_down();
    puts("8 iOS audio route/budget policy tests passed");
    return 0;
}
