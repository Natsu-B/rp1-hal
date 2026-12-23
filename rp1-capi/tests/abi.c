/* Uses every symbol of rp1.h at its published type and value. Extend it when the ABI grows; a
 * change to an existing line is an ABI break. */
#include "rp1.h"

#include <assert.h>
#include <stdio.h>
#include <string.h>

static uint64_t (*const deadline_after_us)(uint64_t) = rp1_deadline_after_us;
static const char *(*const last_error)(void) = rp1_last_error;
static int (*const open_rp1)(rp1_t **) = rp1_open;
static int (*const wait_ready)(rp1_t *, uint64_t) = rp1_wait_ready;
static int (*const close_rp1)(rp1_t *) = rp1_close;
static int (*const client_open)(rp1_t *, const char *, const rp1_type_t *, const rp1_type_t *,
                                rp1_client_t **) = rp1_client_open;
static int (*const client_call)(rp1_client_t *, const void *, size_t, void *, size_t,
                                uint64_t) = rp1_client_call;
static int (*const client_close)(rp1_client_t *) = rp1_client_close;

static_assert(sizeof(rp1_type_t) == 16, "rp1_type_t size");
static_assert(offsetof(rp1_type_t, id) == 0, "rp1_type_t.id offset");
static_assert(offsetof(rp1_type_t, size) == 8, "rp1_type_t.size offset");
static_assert(_Generic(((rp1_type_t *)0)->id, uint64_t: 1, default: 0), "rp1_type_t.id type");
static_assert(_Generic(((rp1_type_t *)0)->size, size_t: 1, default: 0), "rp1_type_t.size type");
static_assert(RP1_TYPE_ID_U32 == 0x4d2bdf193e8526d1, "RP1_TYPE_ID_U32");

static_assert(RP1_E_INVALID == -1, "RP1_E_INVALID");
static_assert(RP1_E_WRONG_THREAD == -2, "RP1_E_WRONG_THREAD");
static_assert(RP1_E_IO == -3, "RP1_E_IO");
static_assert(RP1_E_TIMEOUT == -4, "RP1_E_TIMEOUT");
static_assert(RP1_E_NOTIFY_LOST == -5, "RP1_E_NOTIFY_LOST");
static_assert(RP1_E_BUSY == -6, "RP1_E_BUSY");
static_assert(RP1_E_NOT_READY == -7, "RP1_E_NOT_READY");
static_assert(RP1_E_ENDPOINT == -8, "RP1_E_ENDPOINT");
static_assert(RP1_E_INCOMPATIBLE == -9, "RP1_E_INCOMPATIBLE");
static_assert(RP1_E_UNSUPPORTED == -10, "RP1_E_UNSUPPORTED");
static_assert(RP1_E_STARTUP == -11, "RP1_E_STARTUP");
static_assert(RP1_E_PEER_STOPPED == -12, "RP1_E_PEER_STOPPED");
static_assert(RP1_E_RESTARTED == -13, "RP1_E_RESTARTED");
static_assert(RP1_E_LINK_DOWN == -14, "RP1_E_LINK_DOWN");
static_assert(RP1_E_OTHER == -15, "RP1_E_OTHER");

#define CHECK(condition)                                                                       \
    do {                                                                                       \
        if (!(condition)) {                                                                    \
            fprintf(stderr, "line %d: %s\n", __LINE__, #condition);                            \
            return 1;                                                                          \
        }                                                                                      \
    } while (0)

int main(void)
{
    const rp1_type_t word = {RP1_TYPE_ID_U32, sizeof(uint32_t)};
    rp1_client_t *client = NULL;
    uint32_t value = 0;

    CHECK(strcmp(last_error(), "") == 0);
    CHECK(open_rp1(NULL) == RP1_E_INVALID);
    CHECK(strcmp(last_error(), "out is NULL") == 0);
    CHECK(wait_ready(NULL, 0) == RP1_E_INVALID);
    CHECK(client_open(NULL, "ping", &word, &word, &client) == RP1_E_INVALID && !client);
    CHECK(client_call(NULL, &value, sizeof value, &value, sizeof value, 0) == RP1_E_INVALID);
    CHECK(strcmp(last_error(), "the handle is NULL") == 0);
    CHECK(client_close(NULL) == 0);
    CHECK(close_rp1(NULL) == 0);
    CHECK(strcmp(last_error(), "the handle is NULL") == 0);
    CHECK(deadline_after_us(UINT64_MAX) == UINT64_MAX);
    CHECK(deadline_after_us(0) != 0 && deadline_after_us(0) != UINT64_MAX);
    return 0;
}
