/* SPDX-License-Identifier: GPL-3.0-or-later */
#ifndef MIKAGE_ARTEMIS_H
#define MIKAGE_ARTEMIS_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* The C interface of the Artemis runtime for app hosts (crates/mikage-artemis).
 *
 * A session runs one game: open it, give it a CAMetalLayer to draw into, then
 * call artemis_step once per display frame and pass the input on. Sound,
 * including the soundtrack of movies, is mixed here and pulled by the host
 * with artemis_audio_render.
 *
 * Every call except artemis_audio_render belongs on the thread that opened
 * the session (the main thread). Strings are UTF-8; those passed in are
 * borrowed for the duration of the call. */

#define ARTEMIS_ABI_VERSION 1u

typedef struct ArtemisSession ArtemisSession;
typedef struct ArtemisAudio ArtemisAudio;

typedef struct {
    uint32_t struct_size;  /* sizeof(ArtemisConfig) */
    const char *game_dir;  /* the folder with system.ini or root.pfs */
    const char *save_dir;  /* where saves and settings are written and read */
    const char *platform;  /* the system.ini section to boot ("windows",
                              "android", "ios"), or NULL for the first of
                              android, ios and windows that the game has */
} ArtemisConfig;

enum {
    ARTEMIS_RUNNING = 0,
    ARTEMIS_ENDED = 1,   /* the game quit */
    ARTEMIS_FAILED = 2,  /* see artemis_last_error */
};

enum {
    ARTEMIS_POINTER_MOVE = 0,
    ARTEMIS_POINTER_LEFT_DOWN = 1,
    ARTEMIS_POINTER_LEFT_UP = 2,
    ARTEMIS_POINTER_RIGHT_DOWN = 3,
    ARTEMIS_POINTER_RIGHT_UP = 4,
};

enum {
    ARTEMIS_TOUCH_DOWN = 0,
    ARTEMIS_TOUCH_MOVE = 1,
    ARTEMIS_TOUCH_UP = 2,
};

/* The game menu's commands and the state of its controls. The values are the
 * app's own (GameCommand, GameControlState). */
enum {
    ARTEMIS_COMMAND_AUTO = 1,
    ARTEMIS_COMMAND_SKIP = 2,
    ARTEMIS_COMMAND_QUICK_SAVE = 3,
    ARTEMIS_COMMAND_QUICK_LOAD = 4,
    ARTEMIS_COMMAND_BACKLOG = 5,
    ARTEMIS_COMMAND_SAVE = 6,
    ARTEMIS_COMMAND_LOAD = 7,
};
enum {
    ARTEMIS_CONTROL_AUTO = 1 << 0,
    ARTEMIS_CONTROL_SKIP = 1 << 1,
    ARTEMIS_CONTROL_CAN_AUTO = 1 << 8,
    ARTEMIS_CONTROL_CAN_SKIP = 1 << 9,
    ARTEMIS_CONTROL_CAN_QUICK_SAVE = 1 << 10,
    ARTEMIS_CONTROL_CAN_QUICK_LOAD = 1 << 11,
    ARTEMIS_CONTROL_CAN_BACKLOG = 1 << 12,
    ARTEMIS_CONTROL_CAN_SAVE = 1 << 13,
    ARTEMIS_CONTROL_CAN_LOAD = 1 << 14,
};

uint32_t artemis_abi_version(void);

/* The last error on this thread, or "". Valid until the next call. */
const char *artemis_last_error(void);

/* Engine log records: level 1 error, 2 warn, 3 info, 4 debug. The message is
 * valid during the call, which can come from any thread. NULL stops them. */
typedef void (*artemis_log_callback)(int32_t level, const char *message, void *context);
void artemis_set_log_callback(artemis_log_callback callback, void *context, int32_t max_level);

/* A TTF or OTF file for the sessions opened after the call. The first one
 * draws text whose font the game names but does not bring; all of them, in
 * order, draw characters that the game's own font lacks. Returns 1, or 0
 * when the file can't be read as a font. */
int32_t artemis_register_font(const char *path);
void artemis_clear_fonts(void);

/* Opens and boots a game. NULL on failure (see artemis_last_error). */
ArtemisSession *artemis_open(const ArtemisConfig *config);

/* The system.ini section the game booted with, in lower case. Valid as long
 * as the session. */
const char *artemis_platform(const ArtemisSession *session);

/* The game's screen size in pixels. */
void artemis_screen_size(const ArtemisSession *session, uint32_t *width, uint32_t *height);

/* Draws into metal_layer, a CAMetalLayer of width x height drawable pixels.
 * The picture fills the layer, so the host gives it the game's aspect ratio.
 * Call again after the size changed. The layer must outlive the session or
 * artemis_detach_surface. Returns 0, or -1 on failure. */
int32_t artemis_set_surface(ArtemisSession *session, void *metal_layer, uint32_t width_px, uint32_t height_px);
void artemis_detach_surface(ArtemisSession *session);

/* Advances the game by dt_ms and draws. Returns ARTEMIS_RUNNING,
 * ARTEMIS_ENDED or ARTEMIS_FAILED. */
int32_t artemis_step(ArtemisSession *session, uint32_t dt_ms);

/* The pointer, in game pixels (artemis_screen_size). */
void artemis_pointer(ArtemisSession *session, int32_t phase, float x, float y);
/* A finger, in game pixels. Sent besides the pointer, for the games that read
 * touches (mostly their Android and iOS versions). */
void artemis_touch(ArtemisSession *session, uint32_t id, int32_t phase, float x, float y);
/* Mouse wheel: positive notches up, negative down. */
void artemis_wheel(ArtemisSession *session, int32_t notches);
/* Windows virtual-key code: 0x0D Enter, 0x1B Escape, 0x11 Ctrl... */
void artemis_key(ArtemisSession *session, int32_t vk, int32_t down);

/* The app left (0) or regained (1) the foreground: held input is released
 * and games that save when they leave the screen do. Don't step in the
 * background. */
void artemis_set_focused(ArtemisSession *session, int32_t focused);

/* Runs one of ARTEMIS_COMMAND_*. Returns 1, or 0 when the game has no way to
 * do it now. Auto and skip toggle; saving and loading press the game's own
 * buttons, so its scripts apply their own rules. */
int32_t artemis_run_command(ArtemisSession *session, int32_t command);
/* ARTEMIS_CONTROL_* bits. */
uint32_t artemis_controls(ArtemisSession *session);

/* What the game asks of the host. */
enum {
    ARTEMIS_EVENT_NONE = 0,
    ARTEMIS_EVENT_DIALOG = 1,    /* title, text, has_cancel, has_text_field,
                                    value (initial text), max_length: the game
                                    waits for artemis_answer_dialog */
    ARTEMIS_EVENT_CAPTION = 2,   /* text: the window title */
    ARTEMIS_EVENT_OPEN_URL = 3,  /* text */
    ARTEMIS_EVENT_CLIPBOARD = 4, /* text to copy */
    ARTEMIS_EVENT_VIBRATE = 5,   /* max_length: milliseconds */
};
typedef struct {
    uint32_t struct_size;  /* sizeof(ArtemisEvent) */
    int32_t kind;
    const char *title;
    const char *text;
    const char *value;
    int32_t has_cancel;
    int32_t has_text_field;
    int32_t max_length;    /* 0: no limit */
} ArtemisEvent;
/* Takes the next event after a step. Returns 1, or 0 when there is none. The
 * strings are never NULL and stay valid until the next call. */
int32_t artemis_next_event(ArtemisSession *session, ArtemisEvent *event);
void artemis_answer_dialog(ArtemisSession *session, int32_t accepted, const char *text);

/* The game's picture at its own resolution, top-down opaque RGBA8.
 * Returns the bytes written, or 0 (needs width * height * 4). */
uint64_t artemis_capture(ArtemisSession *session, uint8_t *pixels, uint64_t capacity);

/* Sound, once per session: interleaved stereo floats at
 * artemis_audio_sample_rate. artemis_audio_render never blocks or allocates;
 * call it from one thread at a time. Release it after artemis_close. */
ArtemisAudio *artemis_audio(ArtemisSession *session);
uint32_t artemis_audio_sample_rate(void);
void artemis_audio_render(ArtemisAudio *audio, float *out, uint32_t frames);
void artemis_audio_release(ArtemisAudio *audio);

/* Saves what the game saves on exit and ends the session. */
void artemis_close(ArtemisSession *session);

#ifdef __cplusplus
}
#endif

#endif
