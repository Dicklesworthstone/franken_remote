// Original observation callback and texture custody at the Metal submission
// boundary. No clock or session policy lives here: the callback samples the
// retained Rust owner. The renderer serializes binding/use/retirement; no
// authority or geometry lock may survive a callback or native submission.
#ifndef FR_MACOS_PRESENTATION_H
#define FR_MACOS_PRESENTATION_H

#include <stdbool.h>
#include <stddef.h>

typedef int (*FrMacPresentationStopped)(void *);
typedef void (*FrMacPresentationRelease)(void *);
typedef bool (*FrMacPresentationAvailable)(void *);

typedef struct {
    void *context;
    FrMacPresentationStopped stopped;
    FrMacPresentationRelease release;
    bool bound;
    bool retired;
} FrMacPresentation;

// Transfer the context only on success, exactly once, before native playback.
// Unbound renderers remain usable by the explicit standalone backend; network
// renderers bind their original observation before transfer to the media task.
static inline bool fr_mac_presentation_bind(FrMacPresentation *owner, void *context,
                                            FrMacPresentationStopped stopped,
                                            FrMacPresentationRelease release) {
    if (!owner || owner->bound || owner->retired || !context || !stopped || !release)
        return false;
    owner->context = context;
    owner->stopped = stopped;
    owner->release = release;
    owner->bound = true;
    return true;
}

// Call after native preparation and immediately before commit, with no geometry
// lock held. The borrowed native reader loads only the original window's atomic
// flags; re-read after the Rust callback because time sampling may be delayed.
// A new renderer cannot replace this callback or revive its old pixels.
static inline bool fr_mac_presentation_current(FrMacPresentation *owner,
                                               void *native_context,
                                               FrMacPresentationAvailable available) {
    if (!owner || owner->retired || !available) return false;
    if (!available(native_context)) {
        owner->retired = true;
        return false;
    }
    if (owner->bound && owner->stopped(owner->context)) {
        owner->retired = true;
        return false;
    }
    if (!available(native_context)) {
        owner->retired = true;
        return false;
    }
    return true;
}

// The renderer's last release owns this call, after all synchronous native
// users have retired. Clear every callback slot before releasing the context.
static inline void fr_mac_presentation_release(FrMacPresentation *owner) {
    if (!owner) return;
    void *context = owner->context;
    FrMacPresentationRelease release = owner->release;
    owner->context = NULL;
    owner->stopped = NULL;
    owner->release = NULL;
    owner->retired = true;
    if (context && release) release(context);
}

// Before commit these references belong to the synchronous native call; after
// commit they belong to its completion handler. Refusal on an uncommitted
// command must release them itself. Clearing first makes a later no-op handler
// or retirement harmless; these two owners never execute concurrently.
typedef struct {
    const void *luma;
    const void *chroma;
} FrMacPresentationPlanes;

static inline void fr_mac_presentation_planes_release(FrMacPresentationPlanes *planes,
                                                       void (*release)(const void *)) {
    const void *luma = planes->luma;
    const void *chroma = planes->chroma;
    planes->luma = NULL;
    planes->chroma = NULL;
    if (luma) release(luma);
    if (chroma) release(chroma);
}

#endif
