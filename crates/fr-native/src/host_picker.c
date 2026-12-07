/* Pre-session, locally owned machine chooser. No network callbacks, grabs,
 * session handles or input injection. Rows are borrowed immutable display
 * data until close; only their original ordinal can leave this boundary. */
#define _POSIX_C_SOURCE 200809L
#include "x11_connection.h"
#include <xcb/xcb.h>
#include <xcb/xcbext.h>
#include <X11/extensions/XKBproto.h>
#include <sys/uio.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

struct fr_host_row { char name[255], stable_id[129]; uint32_t path; char probe[65]; };
/* Keys before KEY_REQUIRED must exist in the keymap. F2-F9 toggle the
 * optional connection choices and may be absent (then only clicks do). */
enum { KEY_ESCAPE, KEY_ENTER, KEY_UP, KEY_DOWN, KEY_LEFT, KEY_RIGHT,
       KEY_PAGE_UP, KEY_PAGE_DOWN, KEY_HOME, KEY_END, KEY_REQUIRED,
       KEY_F2 = KEY_REQUIRED, KEY_F3, KEY_F4, KEY_F5, KEY_F6, KEY_F7, KEY_F8, KEY_F9, KEY_BACKSPACE, KEY_DELETE, KEY_COUNT };
/* Optional host-picker connection choices (`fr app`): local preferences for
 * the next command line, never authority. Must match host_picker.rs. */
#define CHOICE_NONE UINT32_MAX
#define CHOICE_AUDIO 8u
#define CHOICE_FILES 16u
#define CHOICE_RECEIVE 32u
#define CHOICE_MICROPHONE 64u
#define CHOICE_PICK_FILES 128u
#define CHOICE_ALL 255u
#define NOTICE_MAX 384
#define MAX_ROWS 1024
#define MAX_FILTER 24
struct fr_host_picker {
    xcb_connection_t *c;
    xcb_window_t window;
    xcb_atom_t protocols, close, clock;
    xcb_font_t font;
    xcb_gcontext_t gc;
    const struct fr_host_row *rows;
    uint32_t count, visible, selected, first, page_rows;
    /* Visible ordinals index this ordered projection into the original rows. */
    uint16_t matches[MAX_ROWS];
    char filter[MAX_FILTER + 1], search_key[256];
    uint8_t filter_changed, layout_timed;
    uint32_t layout_sequence, layout_at;
    xcb_atom_t layout;
    uint16_t width, height, columns, line, ascent, header, row_height, char_width;
    uint8_t keycodes[KEY_COUNT], held[32], xkb;
    uint8_t mapped, focused, ready, dirty, pressed, pending, candidate, rearm;
    uint32_t press_at, press_row, baseline, sequence, barrier_kind, candidate_age;
    uint64_t barrier_mono, candidate_mono, revision;
    /* Choices: the current bits, and each toggle's row and column span
     * in the footer, for clicks. */
    uint8_t has_choices, playback_audio_available, receive_available, microphone_available;
    uint32_t choices;
    int choice_y[8];
    uint16_t choice_from[8], choice_to[8];
    char notice[NOTICE_MAX + 1];
};

static int checked(struct fr_host_picker *h, xcb_void_cookie_t cookie) {
    xcb_generic_error_t *error = xcb_request_check(h->c, cookie);
    int ok = !error && !xcb_connection_has_error(h->c);
    free(error); return ok;
}
static xcb_atom_t atom(struct fr_host_picker *h, const char *name) {
    xcb_generic_error_t *error = NULL;
    xcb_intern_atom_reply_t *reply = xcb_intern_atom_reply(h->c,
        xcb_intern_atom(h->c, 0, (uint16_t)strlen(name), name), &error);
    xcb_atom_t value = reply && !error ? reply->atom : XCB_NONE;
    free(reply); free(error); return value;
}
static int property(struct fr_host_picker *h, xcb_atom_t name, xcb_atom_t type,
                    uint8_t format, uint32_t count, const void *data) {
    return name && checked(h, xcb_change_property_checked(h->c,
        XCB_PROP_MODE_REPLACE, h->window, name, type, format, count, data));
}
static uint64_t monotonic_ms(void) {
    struct timespec value;
    if (clock_gettime(CLOCK_MONOTONIC, &value) || value.tv_sec < 0 ||
        (uint64_t)value.tv_sec > (UINT64_MAX - 999) / 1000) return 0;
    return (uint64_t)value.tv_sec * 1000 + (uint64_t)value.tv_nsec / 1000000 + 1;
}

/* Detectable repeat preserves the first physical down timestamp. Selecting
 * XKB map/name events also invalidates unchanged-valued map replacements. */
static xcb_extension_t xkb_extension = { "XKEYBOARD", 0 };
static uint32_t xkb_request(struct fr_host_picker *h, uint8_t opcode,
                            int is_void, void *body, size_t size) {
    struct iovec parts[4] = {{0}};
    parts[2].iov_base = body; parts[2].iov_len = size;
    parts[3].iov_len = (-size) & 3;
    xcb_protocol_request_t request = {2, &xkb_extension, opcode, (uint8_t)is_void};
    return xcb_send_request(h->c, XCB_REQUEST_CHECKED, parts + 2, &request);
}
static void *xkb_reply(struct fr_host_picker *h, uint32_t sequence) {
    xcb_generic_error_t *error = NULL;
    void *reply = xcb_wait_for_reply(h->c, sequence, &error);
    if (error || xcb_connection_has_error(h->c)) { free(reply); reply = NULL; }
    free(error); return reply;
}
/* The keycodes of the picker's keys in the core keyboard's current map. Read
 * at open and again after every keymap notification: switching between
 * keyboard devices (a second keyboard, a security key, XTest) replaces the
 * map, and later keys use the new one. */
static int keymap(struct fr_host_picker *h) {
    static const uint32_t symbols[KEY_COUNT] = {
        0xff1b, 0xff0d, 0xff52, 0xff54, 0xff51, 0xff53,
        0xff55, 0xff56, 0xff50, 0xff57, 0xffbf, 0xffc0, 0xffc1, 0xffc2, 0xffc3, 0xffc4, 0xffc5, 0xffc6, 0xff08, 0xffff
    };
    memset(h->keycodes, 0, sizeof(h->keycodes));
    const xcb_setup_t *setup = xcb_get_setup(h->c);
    unsigned count = (unsigned)setup->max_keycode - setup->min_keycode + 1;
    if (!count || count > 248) return 0;
    xcb_generic_error_t *error = NULL;
    xcb_get_keyboard_mapping_reply_t *map = xcb_get_keyboard_mapping_reply(h->c,
        xcb_get_keyboard_mapping(h->c, setup->min_keycode, (uint8_t)count), &error);
    if (!map || error || !map->keysyms_per_keycode || map->keysyms_per_keycode > 32 ||
        xcb_get_keyboard_mapping_keysyms_length(map) != (int)(count * map->keysyms_per_keycode)) {
        free(map); free(error); return 0;
    }
    memset(h->search_key, 0, sizeof(h->search_key));
    const xcb_keysym_t *keys = xcb_get_keyboard_mapping_keysyms(map);
    for (unsigned i = 0; i < count; ++i) {
        xcb_keysym_t sym = keys[i * map->keysyms_per_keycode];
        if (sym >= 'A' && sym <= 'Z') sym += 'a' - 'A';
        if ((sym >= 'a' && sym <= 'z') || (sym >= '0' && sym <= '9') || sym == '.' || sym == '-')
            h->search_key[setup->min_keycode + i] = (char)sym;
        for (unsigned key = 0; key < KEY_COUNT; ++key) {
            if (!h->keycodes[key] && keys[i * map->keysyms_per_keycode] == symbols[key])
                h->keycodes[key] = (uint8_t)(setup->min_keycode + i);
        }
    }
    free(map); free(error);
    for (unsigned key = 0; key < KEY_REQUIRED; ++key) if (!h->keycodes[key]) return 0;
    return 1;
}
static int keyboard(struct fr_host_picker *h) {
    const xcb_query_extension_reply_t *extension = xcb_get_extension_data(h->c, &xkb_extension);
    if (!extension || !extension->present) return 0;
    h->xkb = extension->first_event;
    xkbUseExtensionReq use = {0}; use.wantedMajor = 1;
    xkbUseExtensionReply *version = xkb_reply(h,
        xkb_request(h, X_kbUseExtension, 0, &use, sizeof(use)));
    int ok = version && version->supported && !version->length;
    free(version); if (!ok) return 0;
    xkbSelectEventsReq select = {0}; select.deviceSpec = XkbUseCoreKbd;
    select.affectWhich = select.selectAll = XkbNewKeyboardNotifyMask | XkbMapNotifyMask | XkbNamesNotifyMask;
    select.affectMap = select.map = XkbAllMapComponentsMask;
    xcb_void_cookie_t cookie = { xkb_request(h, X_kbSelectEvents, 1, &select, sizeof(select)) };
    if (!checked(h, cookie)) return 0;
    xkbPerClientFlagsReq flags = {0}; flags.deviceSpec = XkbUseCoreKbd;
    flags.change = flags.value = XkbPCF_DetectableAutoRepeatMask;
    xkbPerClientFlagsReply *repeat = xkb_reply(h,
        xkb_request(h, X_kbPerClientFlags, 0, &flags, sizeof(flags)));
    ok = repeat && !repeat->length && (repeat->supported & XkbPCF_DetectableAutoRepeatMask) &&
        (repeat->value & XkbPCF_DetectableAutoRepeatMask);
    free(repeat); if (!ok) return 0;
    return keymap(h);
}

static void invalidate(struct fr_host_picker *h) {
    ++h->revision;
    h->pressed = h->pending = h->candidate = 0;
    if (h->barrier_kind == 2) h->barrier_kind = 0;
}
static int held(const struct fr_host_picker *h) {
    for (unsigned i = 0; i < sizeof(h->held); ++i) if (h->held[i]) return 1;
    return 0;
}
static int contains_filter(const char *value, const char *filter) {
    if (!*filter) return 1;
    for (; *value; ++value) {
        size_t i = 0;
        while (filter[i]) {
            char ch = value[i];
            if (ch >= 'A' && ch <= 'Z') ch += 'a' - 'A';
            if (ch != filter[i]) break;
            ++i;
        }
        if (!filter[i]) return 1;
    }
    return 0;
}

static void project_rows(struct fr_host_picker *h) {
    h->visible = h->selected = h->first = 0;
    for (uint32_t i = 0; i < h->count; ++i) {
        if (contains_filter(h->rows[i].name, h->filter) ||
            contains_filter(h->rows[i].stable_id, h->filter))
            h->matches[h->visible++] = (uint16_t)i;
    }
}

static void edit_filter(struct fr_host_picker *h, unsigned slot, char letter) {
    size_t n = strlen(h->filter);
    if (slot == KEY_BACKSPACE && n) h->filter[n - 1] = 0;
    else if (slot == KEY_DELETE && n) h->filter[0] = 0;
    else if (letter && n < MAX_FILTER) {
        h->filter[n] = letter;
        h->filter[n + 1] = 0;
    } else return;
    project_rows(h);
    h->dirty = h->filter_changed = 1;
}

/* A press queued before the server painted an edited list must never select
 * the replacement row under the old pointer or keyboard highlight. */
static int can_choose(const struct fr_host_picker *h, uint32_t time) {
    uint32_t since = time - h->layout_at;
    return h->visible && !h->filter_changed && !h->layout_sequence &&
        (!h->layout_timed || (since && since < (1u << 31)));
}

static int row_at(const struct fr_host_picker *h, int16_t x, int16_t y, uint32_t *row) {
    if (x < 12 || x >= (int)h->width - 12 || y < (int)h->header) return 0;
    unsigned offset = ((unsigned)y - h->header) / h->row_height;
    if (offset >= h->page_rows || h->first + offset >= h->visible) return 0;
    *row = h->first + offset; return 1;
}
/* Sample actual focus, every keyboard key, and all pointer buttons. This is a
 * final observation, not a server grab or an atomic claim about future input. */
static int released(struct fr_host_picker *h, int pointer_row) {
    xcb_generic_error_t *error = NULL;
    xcb_get_input_focus_reply_t *focus = xcb_get_input_focus_reply(h->c,
        xcb_get_input_focus(h->c), &error);
    int ok = focus && !error, focused = ok && focus->focus == h->window;
    free(focus); free(error); if (!ok) return -1;
    error = NULL;
    xcb_query_keymap_reply_t *keys = xcb_query_keymap_reply(h->c, xcb_query_keymap(h->c), &error);
    ok = keys && !error;
    int down = 0;
    if (ok) for (unsigned i = 0; i < sizeof(keys->keys); ++i) down |= keys->keys[i];
    free(keys); free(error); if (!ok) return -1;
    error = NULL;
    xcb_query_pointer_reply_t *pointer = xcb_query_pointer_reply(h->c,
        xcb_query_pointer(h->c, h->window), &error);
    ok = pointer && !error;
    uint32_t row = 0;
    int inside = ok && pointer->same_screen && (!pointer_row ||
        (row_at(h, pointer->win_x, pointer->win_y, &row) && row == h->press_row));
    if (ok) down |= pointer->mask & (XCB_BUTTON_MASK_1 | XCB_BUTTON_MASK_2 |
        XCB_BUTTON_MASK_3 | XCB_BUTTON_MASK_4 | XCB_BUTTON_MASK_5);
    free(pointer); free(error);
    return !ok || xcb_connection_has_error(h->c) ? -1 : focused && inside && !down;
}
static int barrier(struct fr_host_picker *h, uint32_t kind) {
    if (h->sequence) {
        if (kind == 1) h->rearm = 1;
        return 1;
    }
    h->barrier_mono = monotonic_ms();
    if (!h->barrier_mono) return 0;
    xcb_void_cookie_t request = xcb_change_property_checked(h->c, XCB_PROP_MODE_REPLACE,
        h->window, h->clock, XCB_ATOM_CARDINAL, 32, 1, &kind);
    h->sequence = request.sequence; h->barrier_kind = kind;
    return h->sequence && xcb_flush(h->c) > 0;
}
static int text(struct fr_host_picker *h, const char *value, int y) {
    size_t length = strlen(value), offset = 0;
    while (offset < length) {
        size_t count = length - offset;
        if (count > h->columns) count = h->columns;
        xcb_image_text_8(h->c, (uint8_t)count, h->window, h->gc, 12,
            (int16_t)(y + h->ascent), value + offset);
        y += h->line; offset += count;
    }
    return y;
}
static void colors(struct fr_host_picker *h, uint32_t foreground, uint32_t background) {
    uint32_t values[] = { foreground, background };
    xcb_change_gc(h->c, h->gc, XCB_GC_FOREGROUND | XCB_GC_BACKGROUND, values);
}
/* Clipboard sharing follows a control grant: view-only shows it as "-" and
 * ignores its toggle, keeping the remembered value for the next control. */
static void toggle(struct fr_host_picker *h, uint32_t bit) {
    if (!h->has_choices || (bit == 2u && !(h->choices & 1u)) ||
        ((bit == CHOICE_FILES || bit == CHOICE_PICK_FILES || bit == CHOICE_RECEIVE || bit == CHOICE_MICROPHONE) && !(h->choices & 1u)) ||
        (bit == CHOICE_RECEIVE && !h->receive_available) ||
        (bit == CHOICE_MICROPHONE && !h->microphone_available) ||
        (bit == CHOICE_AUDIO && !h->playback_audio_available)) return;
    h->choices ^= bit; h->dirty = 1;
    /* File and microphone choices are one-use consent, not a remembered preference. A role
     * downgrade clears it; returning to control needs a new explicit toggle. */
    if (!(h->choices & 1u)) h->choices &= ~(CHOICE_FILES | CHOICE_PICK_FILES | CHOICE_RECEIVE | CHOICE_MICROPHONE);
}
static int choice_at(const struct fr_host_picker *h, int16_t x, int16_t y, uint32_t *bit) {
    if (!h->has_choices || !h->char_width || x < 12) return 0;
    unsigned column = ((unsigned)x - 12) / h->char_width;
    for (unsigned i = 0; i < 8; ++i) {
        if (y >= h->choice_y[i] && y < h->choice_y[i] + (int)h->line &&
            column >= h->choice_from[i] && column < h->choice_to[i]) { *bit = 1u << i; return 1; }
    }
    return 0;
}
static void draw_choices(struct fr_host_picker *h, int y) {
    static const char *const full[8] = { "View and control", "Share clipboard", "Ask which display", "Play host audio", "Send files (this connection)", "Receive files (this connection)", "Show microphone controls", "Choose files now" };
    static const char *const brief[8] = { "Control", "Clipboard", "Display", "Audio", "Send files once", "Receive once", "Mic controls", "Pick files" };
    int wide = h->columns >= 75;
    /* Four rows keep every option visible even at the 40-column minimum. */
    for (unsigned group = 0; group < 4; ++group) {
        char line[128];
        size_t at = 0;
        for (unsigned i = group * 2; i < 8 && i < group * 2 + 2 && at < sizeof(line); ++i) {
            int disabled = ((i == 1 || i >= 4) && !(h->choices & 1u)) ||
                (i == 3 && !h->playback_audio_available) || (i == 5 && !h->receive_available) ||
                (i == 6 && !h->microphone_available);
            char mark = disabled ? '-' : (h->choices >> i) & 1u ? 'x' : ' ';
            const char *label = wide ? full[i] : brief[i];
            if (i == 3 && !h->playback_audio_available)
                label = wide ? "Audio unavailable in this build" : "Audio unavailable";
            if (i == 5 && !h->receive_available)
                label = wide ? "Receive: set --receive DIR" : "Set --receive";
            if (i == 6 && !h->microphone_available)
                label = wide ? "Microphone unavailable for this launch" : "Mic unavailable";
            if (i % 2) at += (size_t)snprintf(line + at, sizeof(line) - at, wide ? "   " : " ");
            if (at >= sizeof(line)) break;
            h->choice_from[i] = (uint16_t)at;
            at += (size_t)snprintf(line + at, sizeof(line) - at, wide ? "F%u [%c] %s" : "F%u[%c]%s",
                                   i + 2, mark, label);
            h->choice_to[i] = (uint16_t)(at < sizeof(line) ? at : sizeof(line) - 1);
            h->choice_y[i] = y;
        }
        y = text(h, line, y);
    }
}
static int draw(struct fr_host_picker *h) {
    colors(h, 0x171717, 0xf5f5f5);
    xcb_clear_area(h->c, 0, h->window, 0, 0, h->width, h->height);
    int y = text(h, "Choose a machine (type to filter)", 8);
    y = text(h, "Identity is checked before connecting.", y);
    if (h->notice[0]) {
        /* The previous session's outcome, on at most the two spare header lines. */
        char shown[2 * 240 + 1];
        snprintf(shown, sizeof(shown), "%.*s", (int)(2u * h->columns), h->notice);
        colors(h, 0x8a4b00, 0xf5f5f5);
        text(h, shown, y);
        colors(h, 0x171717, 0xf5f5f5);
    }
    if (!h->visible) text(h, "No matches. Backspace edits, Del clears.", h->header + 4);
    for (uint32_t slot = 0; slot < h->page_rows && h->first + slot < h->visible; ++slot) {
        uint32_t index = h->matches[h->first + slot];
        uint32_t background = h->first + slot == h->selected ? 0x164875 : 0xf5f5f5;
        uint32_t foreground = h->first + slot == h->selected ? 0xffffff : 0x171717;
        uint32_t fill = background;
        xcb_change_gc(h->c, h->gc, XCB_GC_FOREGROUND, &fill);
        xcb_rectangle_t rectangle = { 8, (int16_t)(h->header + slot * h->row_height),
            (uint16_t)(h->width - 16), h->row_height };
        xcb_poly_fill_rectangle(h->c, h->window, h->gc, 1, &rectangle);
        colors(h, foreground, background);
        char value[272];
        snprintf(value, sizeof(value), "Machine: %s", h->rows[index].name);
        y = text(h, value, rectangle.y + 4);
        snprintf(value, sizeof(value), "Node ID: %s", h->rows[index].stable_id);
        y = text(h, value, y);
        const char *path = h->rows[index].path == 1 ? "Path hint: direct" :
            h->rows[index].path == 2 ? "Path hint: relayed" : "Path hint: unknown";
        y = text(h, path, y);
        if (h->rows[index].probe[0]) text(h, h->rows[index].probe, y);
    }
    colors(h, 0x171717, 0xf5f5f5);
    char page[80];
    uint32_t last = h->first + h->page_rows;
    if (last > h->visible) last = h->visible;
    if (h->filter[0]) snprintf(page, sizeof(page), "%u/%u Find: %s", h->visible, h->count, h->filter);
    else snprintf(page, sizeof(page), "Hosts %u-%u of %u", h->first + 1, last, h->count);
    y = (int)h->height - (h->has_choices ? 7 : 4) * h->line - 8;
    y = text(h, page, y);
    y = text(h, "Arrows: move  Page Up/Down: page  Home/End", y);
    /* Every footer line fits one row (at least 40 columns) so the choice line
     * stays inside the reserved footer. */
    y = text(h, !h->has_choices ? "Enter or click: choose  Esc: cancel" :
                h->columns >= 62 ? "Enter or click: connect  Esc: cancel  F2-F9 or click: options" :
                "Enter/click: connect  Esc: cancel", y);
    if (h->has_choices) draw_choices(h, y);
    /* Local accessibility/geometry metadata. It is not read for selection. */
    uint32_t layout[] = { h->width, h->height, h->header, h->row_height,
        h->first, h->page_rows, h->selected, h->visible };
    xcb_void_cookie_t written = xcb_change_property_checked(h->c, XCB_PROP_MODE_REPLACE,
        h->window, h->layout, XCB_ATOM_CARDINAL, 32, 8, layout);
    if (!checked(h, written)) return 0;
    if (h->filter_changed) {
        h->layout_sequence = written.sequence;
        h->filter_changed = 0;
    }
    h->dirty = 0;
    return xcb_flush(h->c) > 0;
}

void fr_host_picker_close(struct fr_host_picker *h) {
    if (!h) return;
    if (h->c) xcb_disconnect(h->c);
    free(h);
}
struct fr_host_picker *fr_host_picker_open(const char *display,
        const struct fr_host_row *rows, uint32_t count, uint32_t choices,
        int playback_audio_available, int receive_available, int microphone_available, const char *notice, uint32_t *window) {
    if (!display || !rows || !count || count > MAX_ROWS || !window) return NULL;
    *window = XCB_NONE;
    if (choices != CHOICE_NONE && (choices & ~CHOICE_ALL)) return NULL;
    if (playback_audio_available != 0 && playback_audio_available != 1) return NULL;
    if (receive_available != 0 && receive_available != 1) return NULL;
    if (microphone_available != 0 && microphone_available != 1) return NULL;
    size_t notice_len = 0;
    if (notice) {
        while (notice_len <= NOTICE_MAX && notice[notice_len]) {
            if ((unsigned char)notice[notice_len] < 32 || (unsigned char)notice[notice_len] > 126) return NULL;
            ++notice_len;
        }
        if (notice_len > NOTICE_MAX) return NULL;
    }
    int probed = 0;
    for (uint32_t i = 0; i < count; ++i) {
        if (!rows[i].name[0] || !memchr(rows[i].name, 0, sizeof(rows[i].name)) ||
            !rows[i].stable_id[0] || !memchr(rows[i].stable_id, 0, sizeof(rows[i].stable_id)) || rows[i].path > 2 ||
            !memchr(rows[i].probe, 0, sizeof(rows[i].probe)))
            return NULL;
        for (size_t j = 0; rows[i].probe[j]; ++j)
            if ((unsigned char)rows[i].probe[j] < 32 || (unsigned char)rows[i].probe[j] > 126) return NULL;
        if (rows[i].probe[0]) probed = 1;
    }
    struct fr_host_picker *h = calloc(1, sizeof(*h));
    if (!h) return NULL;
    h->rows = rows; h->count = count;
    project_rows(h);
    h->has_choices = choices != CHOICE_NONE;
    h->choices = h->has_choices ? choices : 0;
    h->choices &= ~(CHOICE_RECEIVE | CHOICE_MICROPHONE | CHOICE_PICK_FILES);
    if (!(h->choices & 1u)) h->choices &= ~(CHOICE_FILES | CHOICE_PICK_FILES | CHOICE_RECEIVE | CHOICE_MICROPHONE);
    h->microphone_available = (uint8_t)microphone_available;
    h->receive_available = (uint8_t)receive_available;
    if (!h->receive_available) h->choices &= ~CHOICE_RECEIVE;
    h->playback_audio_available = (uint8_t)playback_audio_available;
    if (!h->playback_audio_available) h->choices &= ~CHOICE_AUDIO;
    if (notice_len) memcpy(h->notice, notice, notice_len);
    int screen = 0;
    h->c = fr_xcb_connect(display, &screen);
    if (!h->c || xcb_connection_has_error(h->c)) goto fail;
    xcb_screen_iterator_t it = xcb_setup_roots_iterator(xcb_get_setup(h->c));
    while (screen-- > 0 && it.rem) xcb_screen_next(&it);
    if (!it.rem || it.data->root_depth != 24 || it.data->width_in_pixels < 352 ||
        it.data->height_in_pixels < 360) goto fail;
    h->width = it.data->width_in_pixels > 992 ? 960 : (uint16_t)(it.data->width_in_pixels - 32);
    h->height = it.data->height_in_pixels > 784 ? 720 : (uint16_t)(it.data->height_in_pixels - 64);
    h->font = xcb_generate_id(h->c);
    if (!checked(h, xcb_open_font_checked(h->c, h->font, 5, "fixed"))) goto fail;
    xcb_generic_error_t *error = NULL;
    xcb_query_font_reply_t *font = xcb_query_font_reply(h->c, xcb_query_font(h->c, h->font), &error);
    int valid = font && !error && font->min_bounds.character_width > 0 &&
        font->min_bounds.character_width == font->max_bounds.character_width &&
        font->max_bounds.character_width <= 32 && font->font_ascent > 0 &&
        font->font_ascent + font->font_descent > 0 && font->font_ascent + font->font_descent <= 32;
    if (valid) {
        h->columns = (uint16_t)((h->width - 24) / font->max_bounds.character_width);
        if (h->columns > 240) h->columns = 240;
        h->ascent = (uint16_t)font->font_ascent;
        h->line = (uint16_t)(font->font_ascent + font->font_descent + 3);
        h->char_width = (uint16_t)font->max_bounds.character_width;
    }
    free(font); free(error); if (!valid || h->columns < 40) goto fail;
    h->header = (uint16_t)(4 * h->line + 12);
    h->row_height = (uint16_t)((((263u + h->columns - 1) / h->columns) +
        ((137u + h->columns - 1) / h->columns) + 2 +
        (probed ? (64u + h->columns - 1) / h->columns : 0)) * h->line + 8);
    unsigned footer_lines = h->has_choices ? 7 : 4;
    if (h->height < h->header + footer_lines * h->line + 12 + h->row_height) goto fail;
    h->page_rows = (h->height - h->header - footer_lines * h->line - 12) / h->row_height;
    h->window = xcb_generate_id(h->c);
    uint32_t values[] = { 0xf5f5f5, XCB_EVENT_MASK_EXPOSURE | XCB_EVENT_MASK_STRUCTURE_NOTIFY |
        XCB_EVENT_MASK_FOCUS_CHANGE | XCB_EVENT_MASK_KEY_PRESS | XCB_EVENT_MASK_KEY_RELEASE |
        XCB_EVENT_MASK_BUTTON_PRESS | XCB_EVENT_MASK_BUTTON_RELEASE | XCB_EVENT_MASK_POINTER_MOTION |
        XCB_EVENT_MASK_PROPERTY_CHANGE };
    if (!checked(h, xcb_create_window_checked(h->c, XCB_COPY_FROM_PARENT, h->window,
        it.data->root, 16, 16, h->width, h->height, 0, XCB_WINDOW_CLASS_INPUT_OUTPUT,
        it.data->root_visual, XCB_CW_BACK_PIXEL | XCB_CW_EVENT_MASK, values))) goto fail;
    h->protocols = atom(h, "WM_PROTOCOLS"); h->close = atom(h, "WM_DELETE_WINDOW");
    h->layout = atom(h, "_FR_HOST_PICKER_LAYOUT");
    h->clock = atom(h, "_FR_HOST_PICKER_CLOCK");
    const char title[] = "FrankenRemote - Choose a machine";
    const char class_name[] = "fr\0FrankenRemote\0";
    uint32_t size_hints[18] = {0}, input_hints[9] = {1, 1};
    size_hints[0] = (1u << 4) | (1u << 5);
    size_hints[5] = size_hints[7] = h->width;
    size_hints[6] = size_hints[8] = h->height;
    if (!h->protocols || !h->close || !h->clock || !h->layout ||
        !property(h, h->protocols, XCB_ATOM_ATOM, 32, 1, &h->close) ||
        !property(h, XCB_ATOM_WM_NAME, XCB_ATOM_STRING, 8, sizeof(title) - 1, title) ||
        !property(h, XCB_ATOM_WM_CLASS, XCB_ATOM_STRING, 8, sizeof(class_name) - 1, class_name) ||
        !property(h, XCB_ATOM_WM_NORMAL_HINTS, XCB_ATOM_WM_SIZE_HINTS, 32, 18, size_hints) ||
        !property(h, XCB_ATOM_WM_HINTS, XCB_ATOM_WM_HINTS, 32, 9, input_hints) || !keyboard(h)) goto fail;
    h->gc = xcb_generate_id(h->c);
    uint32_t gc[] = {0x171717, 0xf5f5f5, h->font};
    if (!checked(h, xcb_create_gc_checked(h->c, h->gc, h->window,
        XCB_GC_FOREGROUND | XCB_GC_BACKGROUND | XCB_GC_FONT, gc)) ||
        !checked(h, xcb_map_window_checked(h->c, h->window)) || xcb_flush(h->c) <= 0) goto fail;
    h->dirty = 1; *window = h->window; return h;
fail:
    fr_host_picker_close(h); return NULL;
}

static void navigate(struct fr_host_picker *h, unsigned key) {
    if (!h->visible) return;
    if (key == KEY_HOME) h->selected = 0;
    else if (key == KEY_END) h->selected = h->visible - 1;
    else if (key == KEY_UP && h->selected) --h->selected;
    else if (key == KEY_DOWN && h->selected + 1 < h->visible) ++h->selected;
    else if (key == KEY_PAGE_UP || key == KEY_LEFT)
        h->selected = h->selected > h->page_rows ? h->selected - h->page_rows : 0;
    else if (key == KEY_PAGE_DOWN || key == KEY_RIGHT)
        h->selected = h->selected + h->page_rows < h->visible ? h->selected + h->page_rows : h->visible - 1;
    h->first = (h->selected / h->page_rows) * h->page_rows; h->dirty = 1;
}
static int event(struct fr_host_picker *h, xcb_generic_event_t *event) {
    uint8_t type = event->response_type & 0x7f;
    int synthetic = (event->response_type & 0x80) != 0;
    if (!type) return -1;
    /* A keymap change drops any gesture in progress, so a press read through
     * the old map never confirms. Only a map without the picker's keys ends
     * the picker. */
    if (type == XCB_MAPPING_NOTIFY || type == h->xkb) { invalidate(h); return keymap(h) ? 0 : 4; }
    if (type == XCB_CLIENT_MESSAGE) {
        const xcb_client_message_event_t *close = (const void *)event;
        if (close->window == h->window && close->type == h->protocols &&
            close->format == 32 && close->data.data32[0] == h->close) { invalidate(h); return 3; }
        return 0;
    }
    if (type == XCB_DESTROY_NOTIFY || type == XCB_UNMAP_NOTIFY) { invalidate(h); return 3; }
    if (type == XCB_CONFIGURE_NOTIFY) {
        const xcb_configure_notify_event_t *configure = (const void *)event;
        if (configure->window == h->window && (configure->width != h->width || configure->height != h->height))
            return 4;
    }
    if (type == XCB_FOCUS_OUT) { invalidate(h); h->ready = h->focused = h->rearm = 0; return 0; }
    if (type == XCB_FOCUS_IN && !synthetic) {
        invalidate(h); h->ready = 0; h->focused = 1;
        return barrier(h, 1) ? 0 : -1;
    }
    if (type == XCB_MAP_NOTIFY && !synthetic) { h->mapped = 1; h->dirty = 1; }
    if (type == XCB_EXPOSE) h->dirty = 1;
    if (type == XCB_PROPERTY_NOTIFY) {
        const xcb_property_notify_event_t *clock = (const void *)event;
        if (!synthetic && clock->window == h->window && clock->atom == h->layout &&
            clock->state == XCB_PROPERTY_NEW_VALUE && h->layout_sequence &&
            event->full_sequence == h->layout_sequence) {
            h->layout_at = clock->time;
            h->layout_timed = 1;
            h->layout_sequence = 0;
            return 0;
        }
        if (synthetic || clock->window != h->window || clock->atom != h->clock ||
            clock->state != XCB_PROPERTY_NEW_VALUE || !h->sequence || event->full_sequence != h->sequence) return 0;
        uint32_t kind = h->barrier_kind;
        h->sequence = h->barrier_kind = 0;
        if (h->rearm) {
            /* A focus/held-state reset must not consume the old clock as its
             * baseline or resurrect that clock's discarded positive intent. */
            h->rearm = h->ready = 0;
            invalidate(h);
            return !h->focused || barrier(h, 1) ? 0 : -1;
        }
        if (kind == 1 && h->focused) {
            int all_up = released(h, 0);
            if (all_up < 0) return -1;
            h->baseline = clock->time; h->ready = (uint8_t)all_up;
            if (all_up) memset(h->held, 0, sizeof(h->held));
        } else if (kind == 2 && h->pending) {
            h->candidate_age = clock->time - h->press_at;
            h->candidate_mono = h->barrier_mono;
            h->candidate = h->pending; h->pending = 0;
        }
        return 0;
    }
    if (type == XCB_KEY_PRESS || type == XCB_KEY_RELEASE) {
        const xcb_key_press_event_t *key = (const void *)event;
        if (key->event != h->window) return 0;
        if (synthetic || !key->same_screen || key->detail < 8) { invalidate(h); return 0; }
        unsigned slot = KEY_COUNT;
        for (unsigned i = 0; i < KEY_COUNT; ++i) if (h->keycodes[i] == key->detail) { slot = i; break; }
        unsigned byte = key->detail / 8, mask = 1u << (key->detail % 8);
        int was_down = !!(h->held[byte] & mask), before_held = held(h), down = type == XCB_KEY_PRESS;
        if (down) h->held[byte] |= (uint8_t)mask; else h->held[byte] &= (uint8_t)~mask;
        if (slot == KEY_ESCAPE && down) { invalidate(h); return 3; }
        if (down && was_down && h->pressed == 1 && slot == KEY_ENTER) return 0;
        if (!down && was_down && h->pressed == 1 && slot == KEY_ENTER && !held(h)) {
            h->pressed = 0; h->pending = 1;
            return barrier(h, 2) ? 0 : -1;
        }
        invalidate(h);
        if (!h->ready) return !down && h->focused ? (barrier(h, 1) ? 0 : -1) : 0;
        uint32_t since = key->time - h->baseline;
        if (down && !was_down && since && since < (1u << 31)) {
            /* Read only unmodified group-zero symbols. Search is ASCII and
             * case-insensitive. Control/Alt/group shortcuts stay untouched. */
            if (!(key->state & ~(XCB_MOD_MASK_LOCK | XCB_MOD_MASK_2)) &&
                (slot == KEY_BACKSPACE || slot == KEY_DELETE || h->search_key[key->detail])) {
                edit_filter(h, slot, h->search_key[key->detail]);
                return 0;
            }
            if (before_held) return 0;
            if (slot == KEY_ENTER && can_choose(h, key->time)) {
                h->pressed = 1; h->press_at = key->time; h->press_row = h->selected;
            } else if (slot >= KEY_F2 && slot <= KEY_F9) toggle(h, 1u << (slot - KEY_F2));
            else if (slot < KEY_REQUIRED) navigate(h, slot);
        }
        return 0;
    }
    if (type == XCB_BUTTON_PRESS || type == XCB_BUTTON_RELEASE) {
        const xcb_button_press_event_t *button = (const void *)event;
        if (button->event != h->window) return 0;
        if (synthetic || !button->same_screen) { invalidate(h); return 0; }
        uint32_t row = 0;
        int inside = row_at(h, button->event_x, button->event_y, &row), down = type == XCB_BUTTON_PRESS;
        if (!down && button->detail == 1 && h->pressed == 2 && inside && row == h->press_row) {
            h->pressed = 0; h->pending = 2;
            return barrier(h, 2) ? 0 : -1;
        }
        invalidate(h);
        if (!h->ready) return !down && h->focused ? (barrier(h, 1) ? 0 : -1) : 0;
        uint32_t since = button->time - h->baseline;
        uint32_t bit = 0;
        if (down && !held(h) && since && since < (1u << 31)) {
            if (button->detail == 1 && inside && can_choose(h, button->time)) {
                h->selected = h->press_row = row; h->press_at = button->time;
                h->pressed = 2; h->dirty = 1;
            } else if (button->detail == 1 && choice_at(h, button->event_x, button->event_y, &bit))
                toggle(h, bit);
            else if (button->detail == 4 || button->detail == 5)
                navigate(h, button->detail == 4 ? KEY_PAGE_UP : KEY_PAGE_DOWN);
        }
        return 0;
    }
    if (type == XCB_MOTION_NOTIFY && h->pressed == 2) {
        const xcb_motion_notify_event_t *motion = (const void *)event;
        uint32_t row = 0;
        if (synthetic || !row_at(h, motion->event_x, motion->event_y, &row) || row != h->press_row)
            invalidate(h);
    }
    return 0;
}

/* One bounded batch, including events queued by final focus/key/button
 * queries. A later event can invalidate an earlier candidate in this batch. */
int fr_host_picker_step(struct fr_host_picker *h, uint32_t *ordinal, uint32_t *age_ms,
                        uint32_t *choices) {
    if (!h || !ordinal || !age_ms || !choices || xcb_connection_has_error(h->c)) return -1;
    *choices = CHOICE_NONE;
    unsigned budget = 128;
    uint64_t verified_revision = 0;
    int verified = 0;
    for (unsigned phase = 0; phase < 2; ++phase) {
        xcb_generic_event_t *next;
        while ((next = xcb_poll_for_event(h->c))) {
            int result = event(h, next); free(next);
            if (result) return result;
            if (!--budget) return -2;
        }
        if (xcb_connection_has_error(h->c)) return -1;
        if (!h->candidate) break;
        if (!phase) {
            int all_up = released(h, h->candidate == 2);
            if (all_up < 0) return -1;
            if (!all_up) invalidate(h);
            else { verified_revision = h->revision; verified = 1; }
        }
    }
    if (h->candidate && verified && verified_revision == h->revision) {
        uint64_t now = monotonic_ms();
        if (!now || now < h->candidate_mono) return -1;
        uint64_t elapsed = now - h->candidate_mono;
        uint64_t age = (uint64_t)h->candidate_age + elapsed + 1;
        h->candidate = 0;
        if (age < 250) {
            *ordinal = h->matches[h->press_row]; *age_ms = (uint32_t)age;
            /* The choices shown at confirmation; a toggle after the press
             * already invalidated that candidate. */
            if (h->has_choices) *choices = h->choices;
            return 2;
        }
    }
    if (h->dirty && h->mapped && !draw(h)) return -1;
    return h->mapped ? 1 : 0;
}
