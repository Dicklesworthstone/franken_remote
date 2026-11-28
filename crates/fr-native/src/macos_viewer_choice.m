// Included after the original window's declaration. AppKit owns this one
// modeless sheet; only bounded URL metadata crosses into the Rust policy.
// The sole existing viewer pump dispatches events. Completion blocks borrow
// only their exact native chooser weakly, never a Rust pointer or successor.

// At most one original chooser can occupy this native process. A failed close
// keeps this exact owner even when the Rust Session/Window is finally dropped.
// Final free clears its Rust callbacks and renderer, but cannot erase custody
// or authorize a successor merely because the caller stopped retaining it.
static FrWindowOwner *fr_file_choice_owner;

uint64_t fr_mac_file_choice_time(void) {
    mach_timebase_info_data_t scale;
    if (mach_timebase_info(&scale) != KERN_SUCCESS || !scale.denom) return 0;
    __uint128_t value = (__uint128_t)mach_continuous_time() * scale.numer / scale.denom;
    return value <= UINT64_MAX ? (uint64_t)value : 0;
}

@interface FrConnectedFileChoice : NSObject {
@public
    NSOpenPanel *panel;
    uint64_t serial, completed;
    int result;
    BOOL active;
    size_t length;
    uint8_t bytes[FR_MAC_FILE_SELECTION_BYTES];
}
- (void)complete:(NSModalResponse)response;
@end
@implementation FrConnectedFileChoice
- (void)complete:(NSModalResponse)response {
    if (!active || result) return;
    if (response != NSModalResponseOK) { result = 2; return; }
    completed = fr_mac_file_choice_time();
    result = 3; // malformed native selections are whole-selection refusals
    NSArray<NSURL *> *urls = panel.URLs;
    if (!completed || !urls.count || urls.count > FR_MAC_FILE_SELECTION_PATHS) return;
    for (NSURL *url in urls) {
        if (!url.isFileURL) return;
        NSString *uri = url.absoluteString;
        if (!uri || uri.length > FR_MAC_FILE_SELECTION_BYTES ||
            [uri rangeOfCharacterFromSet:NSCharacterSet.newlineCharacterSet].location != NSNotFound)
            return;
        NSUInteger count = [uri lengthOfBytesUsingEncoding:NSUTF8StringEncoding];
        if (!count || count >= FR_MAC_FILE_SELECTION_BYTES - length) return;
        NSUInteger used = 0;
        if (![uri getBytes:bytes + length maxLength:count usedLength:&used
            encoding:NSUTF8StringEncoding options:0 range:NSMakeRange(0, uri.length)
            remainingRange:NULL] || used != count) return;
        length += count;
        bytes[length++] = '\n';
    }
    result = 1;
}
@end

int fr_mac_window_file_choice_open(void *handle, uint64_t serial) {
    if (!handle || !serial) return FR_MAC_INVALID;
    if (![NSThread isMainThread]) return FR_MAC_THREAD;
    FrWindowOwner *owner = (__bridge FrWindowOwner *)handle;
    uint64_t now = fr_mac_file_choice_time();
    if (!now || !owner->fileChoiceRequestedAt || now < owner->fileChoiceRequestedAt ||
        now - owner->fileChoiceRequestedAt >= UINT64_C(2000000000))
        return FR_MAC_UNAVAILABLE;
    if (fr_file_choice_owner || owner->fileChoiceSerial != serial || owner->fileChoice ||
        owner->fileChoiceCleanupFailed || owner->nativeStopPending ||
        owner->fileSelectionStopped || !owner->fileSelectionContext ||
        ![owner textWindowReady] || ![owner textPhysicalClear] ||
        owner->textActive || owner->textPending || owner->textQuarantine ||
        owner->window.attachedSheet)
        return FR_MAC_UNAVAILABLE;
    // Occupy before any allocation or native call can report terminal loss.
    fr_file_choice_owner = owner;
    @try {
        FrConnectedFileChoice *choice = [FrConnectedFileChoice new];
        if (!choice) return FR_MAC_ALLOCATION;
        choice->serial = serial;
        choice->active = YES;
        // Retain before any AppKit call can synchronously notify window loss.
        owner->fileChoice = choice;
        choice->panel = [NSOpenPanel openPanel];
        if (!choice->panel) return FR_MAC_UNAVAILABLE;
        choice->panel.title = @"Choose files or folders to send";
        choice->panel.message = @"Send up to 8 local files or folders on this connection. Existing destination files are never replaced. Cancel sends nothing.";
        choice->panel.prompt = @"Send selection";
        choice->panel.canChooseFiles = YES;
        choice->panel.canChooseDirectories = YES;
        choice->panel.allowsMultipleSelection = YES;
        choice->panel.canCreateDirectories = NO;
        choice->panel.resolvesAliases = NO;
        choice->panel.treatsFilePackagesAsDirectories = YES;
        choice->panel.releasedWhenClosed = NO;
        [owner pauseFocus];
        if (owner->nativeStopPending || owner->fileSelectionStopped)
            return FR_MAC_UNAVAILABLE;
        // Allocation/configuration can enter AppKit or be preempted. Spend that
        // time against the same original click immediately before showing UI.
        now = fr_mac_file_choice_time();
        if (!now || now < owner->fileChoiceRequestedAt ||
            now - owner->fileChoiceRequestedAt >= UINT64_C(2000000000))
            return FR_MAC_UNAVAILABLE;
        __weak FrConnectedFileChoice *original = choice;
        [choice->panel beginSheetModalForWindow:owner->window completionHandler:^(NSModalResponse response) {
            FrConnectedFileChoice *live = original;
            if (live) [live complete:response];
        }];
        return owner->nativeStopPending ? FR_MAC_UNAVAILABLE : FR_MAC_OK;
    } @catch (NSException *exception) {
        (void)exception;
        return FR_MAC_UNAVAILABLE;
    }
}

// Snapshot only. Never run another event pump or open selected source paths.
int fr_mac_window_file_choice_poll(void *handle, uint64_t serial, uint8_t *bytes,
        size_t capacity, size_t *length, uint64_t *completed) {
    if (!handle || !serial || !bytes || capacity != FR_MAC_FILE_SELECTION_BYTES ||
        !length || !completed) return FR_MAC_INVALID;
    *length = 0;
    *completed = 0;
    if (![NSThread isMainThread]) return FR_MAC_THREAD;
    FrWindowOwner *owner = (__bridge FrWindowOwner *)handle;
    FrConnectedFileChoice *choice = owner->fileChoice;
    if (!choice || choice->serial != serial || owner->fileChoiceSerial != serial ||
        owner->nativeStopPending || owner->fileSelectionStopped ||
        atomic_load_explicit(&owner->lifetime->unavailable, memory_order_acquire))
        return FR_MAC_UNAVAILABLE;
    if (choice->result == 1) {
        if (!choice->length || choice->length > capacity) return FR_MAC_INVALID;
        memcpy(bytes, choice->bytes, choice->length);
        *length = choice->length;
        *completed = choice->completed;
    }
    return choice->result;
}

// serial==0 is terminal cleanup of the original window only. Positive close
// invalidates callbacks before native destruction and proves the exact panel
// is neither shown nor attached. Failure retains the same owner and is sticky.
int fr_mac_window_file_choice_close(void *handle, uint64_t serial) {
    if (!handle) return FR_MAC_INVALID;
    if (![NSThread isMainThread]) return FR_MAC_THREAD;
    FrWindowOwner *owner = (__bridge FrWindowOwner *)handle;
    if (serial && owner->fileChoiceSerial != serial) return FR_MAC_INVALID;
    @try {
        FrConnectedFileChoice *choice = owner->fileChoice;
        if (choice) {
            choice->active = NO;
            NSOpenPanel *panel = choice->panel;
            if (panel.sheetParent) [panel.sheetParent endSheet:panel returnCode:NSModalResponseCancel];
            [panel orderOut:nil];
            [panel close];
            if (panel && (panel.isVisible || panel.sheetParent || owner->window.attachedSheet == panel)) {
                owner->fileChoiceCleanupFailed = YES;
                return FR_MAC_UNAVAILABLE;
            }
            memset(choice->bytes, 0, sizeof(choice->bytes));
            choice->length = 0;
            owner->fileChoice = nil;
        }
        if (owner->fileChoiceCleanupFailed) return FR_MAC_UNAVAILABLE;
        if (fr_file_choice_owner == owner) fr_file_choice_owner = nil;
        return FR_MAC_OK;
    } @catch (NSException *exception) {
        (void)exception;
        owner->fileChoiceCleanupFailed = YES;
        return FR_MAC_UNAVAILABLE;
    }
}

// Input remains parked until the ORIGINAL parent is focused and physically
// clear. Rust then resumes that same Source and discards this whole event turn.
// File-only cancellation may have stopped the intake; it cannot by itself
// prevent returning to an otherwise live original input source.
int fr_mac_window_file_choice_return(void *handle, uint64_t serial) {
    if (!handle || !serial) return FR_MAC_INVALID;
    if (![NSThread isMainThread]) return FR_MAC_THREAD;
    FrWindowOwner *owner = (__bridge FrWindowOwner *)handle;
    if (owner->fileChoiceSerial != serial || owner->fileChoice ||
        owner->fileChoiceCleanupFailed || owner->nativeStopPending)
        return FR_MAC_UNAVAILABLE;
    if (![owner textWindowReady] || !NSApp.isActive || ![owner textPhysicalClear] ||
        NSEvent.pressedMouseButtons || owner->window.attachedSheet)
        return 0;
    double returned = NSProcessInfo.processInfo.systemUptime;
    if (!isfinite(returned) || returned <= 0 || returned < owner->fileChoiceResumedAt)
        return FR_MAC_UNAVAILABLE;
    owner->fileChoiceResumedAt = returned;
    owner->fileChoiceSerial = 0;
    return 1;
}
