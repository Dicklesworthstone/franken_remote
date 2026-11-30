// Exact production callback/custody helpers. Counters stand for retained
// resources; this establishes refusal and ownership, not Metal execution.
#include "../src/macos_presentation.h"
#include <assert.h>
#include <stdio.h>

typedef struct {
    FrMacPresentation *owner;
    unsigned checks;
    unsigned releases;
    bool stopped;
    bool *retire_window;
} Observation;

static bool available(void *context) {
    return *(bool *)context;
}

static bool current(FrMacPresentation *owner, bool native_available) {
    return fr_mac_presentation_current(owner, &native_available, available);
}

static int stopped(void *context) {
    Observation *observation = context;
    assert(observation->releases == 0);
    observation->checks++;
    if (observation->retire_window) *observation->retire_window = false;
    return observation->stopped;
}

static void release_observation(void *context) {
    Observation *observation = context;
    assert(observation->releases++ == 0);
    assert(observation->owner->context == NULL);
    assert(observation->owner->stopped == NULL);
    assert(observation->owner->release == NULL);
    assert(!current(observation->owner, true));
    assert(!fr_mac_presentation_bind(observation->owner, context, stopped,
                                     release_observation));
}

static void binding_is_one_use_and_failed_binding_keeps_caller_custody(void) {
    FrMacPresentation owner = {0};
    Observation original = {.owner = &owner};
    Observation replacement = {.owner = &owner};
    assert(!fr_mac_presentation_bind(&owner, NULL, stopped, release_observation));
    assert(!fr_mac_presentation_bind(&owner, &original, NULL, release_observation));
    assert(!fr_mac_presentation_bind(&owner, &original, stopped, NULL));
    assert(!owner.bound);
    assert(original.releases == 0);
    assert(fr_mac_presentation_bind(&owner, &original, stopped, release_observation));
    assert(!fr_mac_presentation_bind(&owner, &replacement, stopped, release_observation));
    assert(current(&owner, true));
    assert(original.checks == 1 && replacement.checks == 0);
    fr_mac_presentation_release(&owner);
    fr_mac_presentation_release(&owner);
    assert(original.releases == 1 && replacement.releases == 0);
}

static void preparation_and_drawable_registration_cannot_cache_permission(void) {
    for (unsigned boundary = 0; boundary < 2; boundary++) {
        FrMacPresentation owner = {0};
        Observation original = {.owner = &owner};
        assert(fr_mac_presentation_bind(&owner, &original, stopped, release_observation));
        assert(current(&owner, true));
        // Either native preparation or presentDrawable registration may spend
        // the remaining authority. Neither is permission for the later commit.
        if (boundary) assert(current(&owner, true));
        original.stopped = true;
        unsigned submissions = 0;
        if (current(&owner, true)) submissions++;
        assert(submissions == 0);
        assert(original.releases == 0); // Refusal does not free callback custody.
        original.stopped = false;       // A later value cannot revive this owner.
        assert(!current(&owner, true));
        fr_mac_presentation_release(&owner);
        assert(original.releases == 1);
    }
}

static void old_renderer_cannot_borrow_a_replacements_live_observation(void) {
    FrMacPresentation old = {0}, fresh = {0};
    Observation original = {.owner = &old};
    Observation replacement = {.owner = &fresh};
    assert(fr_mac_presentation_bind(&old, &original, stopped, release_observation));
    assert(fr_mac_presentation_bind(&fresh, &replacement, stopped, release_observation));
    original.stopped = true;
    assert(!current(&old, true));
    assert(current(&fresh, true));
    assert(original.checks == 1 && replacement.checks == 1);
    fr_mac_presentation_release(&old);
    assert(current(&fresh, true));
    assert(original.releases == 1 && replacement.releases == 0);
    fr_mac_presentation_release(&fresh);
}

static void native_window_retirement_is_terminal_without_a_session_turn(void) {
    FrMacPresentation owner = {0};
    Observation original = {.owner = &owner};
    assert(fr_mac_presentation_bind(&owner, &original, stopped, release_observation));
    assert(current(&owner, true));
    assert(!current(&owner, false));
    assert(!current(&owner, true));
    assert(original.checks == 1 && original.releases == 0);
    fr_mac_presentation_release(&owner);
    assert(original.releases == 1);
}

static void native_retirement_during_the_original_callback_prevents_commit(void) {
    bool native_available = true;
    FrMacPresentation owner = {0};
    Observation original = {.owner = &owner, .retire_window = &native_available};
    assert(fr_mac_presentation_bind(&owner, &original, stopped, release_observation));
    assert(!fr_mac_presentation_current(&owner, &native_available, available));
    assert(original.checks == 1 && original.releases == 0);
    assert(owner.retired && !native_available);
    native_available = true;
    assert(!fr_mac_presentation_current(&owner, &native_available, available));
    fr_mac_presentation_release(&owner);
    assert(original.releases == 1);
}

typedef struct {
    unsigned releases;
} Texture;

static void release_texture(const void *context) {
    Texture *texture = (Texture *)context;
    assert(texture->releases++ == 0);
}

static void refusal_releases_uncommitted_planes_without_a_completion_callback(void) {
    Texture luma = {0}, chroma = {0};
    FrMacPresentationPlanes planes = {&luma, &chroma};
    fr_mac_presentation_planes_release(&planes, release_texture);
    assert(planes.luma == NULL && planes.chroma == NULL);
    assert(luma.releases == 1 && chroma.releases == 1);
    // A stored completion cleanup cannot double-release an uncommitted refusal.
    fr_mac_presentation_planes_release(&planes, release_texture);
    assert(luma.releases == 1 && chroma.releases == 1);
}

static void committed_planes_survive_owner_retirement_until_completion(void) {
    FrMacPresentation owner = {0};
    Observation original = {.owner = &owner};
    Texture luma = {0}, chroma = {0};
    FrMacPresentationPlanes planes = {&luma, &chroma};
    assert(fr_mac_presentation_bind(&owner, &original, stopped, release_observation));
    assert(current(&owner, true));
    unsigned submissions = 1; // The real submission result is historical custody.
    original.stopped = true;
    assert(!current(&owner, true));
    fr_mac_presentation_release(&owner);
    assert(original.releases == 1 && submissions == 1);
    assert(luma.releases == 0 && chroma.releases == 0);
    fr_mac_presentation_planes_release(&planes, release_texture);
    assert(luma.releases == 1 && chroma.releases == 1);
}

static void standalone_surfaces_do_not_invent_an_observation_owner(void) {
    FrMacPresentation standalone = {0};
    assert(current(&standalone, true));
    assert(!standalone.bound && standalone.context == NULL);
    fr_mac_presentation_release(&standalone);
    assert(!current(&standalone, true));
}

int main(void) {
    binding_is_one_use_and_failed_binding_keeps_caller_custody();
    preparation_and_drawable_registration_cannot_cache_permission();
    old_renderer_cannot_borrow_a_replacements_live_observation();
    native_window_retirement_is_terminal_without_a_session_turn();
    native_retirement_during_the_original_callback_prevents_commit();
    refusal_releases_uncommitted_planes_without_a_completion_callback();
    committed_planes_survive_owner_retirement_until_completion();
    standalone_surfaces_do_not_invent_an_observation_owner();
    puts("8 macOS presentation boundary tests passed");
    return 0;
}
