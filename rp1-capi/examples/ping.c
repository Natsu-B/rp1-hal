/*
 * Calls the "ping" RPC of examples/dual-core, which returns its request, and prints the round
 * trip times: ping [rounds]. Build it as docs/c-client.md describes.
 */
#define _POSIX_C_SOURCE 200809L
#include "rp1.h"

#include <inttypes.h>
#include <stdio.h>
#include <stdlib.h>
#include <time.h>

#define STARTUP_TIMEOUT_US 10000000
#define CALL_TIMEOUT_US 1000000

static int failed(const char *function, int code)
{
    fprintf(stderr, "%s: %s (%d)\n", function, rp1_last_error(), code);
    return -1;
}

static uint64_t now_ns(void)
{
    struct timespec now;
    if (clock_gettime(CLOCK_MONOTONIC, &now)) {
        perror("clock_gettime");
        exit(EXIT_FAILURE);
    }
    return (uint64_t)now.tv_sec * 1000000000 + (uint64_t)now.tv_nsec;
}

static int ping(rp1_client_t *client, uint32_t value, uint64_t *elapsed_us)
{
    uint32_t reply;
    uint64_t start = now_ns();
    int code = rp1_client_call(client, &value, sizeof value, &reply, sizeof reply,
                               rp1_deadline_after_us(CALL_TIMEOUT_US));

    *elapsed_us = (now_ns() - start) / 1000;
    if (code)
        return failed("rp1_client_call", code);
    if (reply != value) {
        fprintf(stderr, "ping %" PRIu32 ": received %" PRIu32 "\n", value, reply);
        return -1;
    }
    return 0;
}

static int compare(const void *a, const void *b)
{
    uint64_t x = *(const uint64_t *)a, y = *(const uint64_t *)b;
    return (x > y) - (x < y);
}

static uint64_t percentile(const uint64_t *sorted, uint64_t n, unsigned p)
{
    return sorted[(n * p + 99) / 100 - 1];
}

static int run(rp1_client_t *client, uint32_t rounds)
{
    uint64_t *samples = calloc(rounds, sizeof *samples);
    int result = 0;

    if (!samples) {
        perror("calloc");
        return -1;
    }
    for (uint32_t i = 0; i < rounds && result == 0; i++)
        result = ping(client, i, &samples[i]);
    if (result == 0) {
        qsort(samples, rounds, sizeof *samples, compare);
        printf("PING_RTT n=%" PRIu32 " failed=0 p50_us=%" PRIu64 " p99_us=%" PRIu64
               " max_us=%" PRIu64 "\n",
               rounds, percentile(samples, rounds, 50), percentile(samples, rounds, 99),
               percentile(samples, rounds, 100));
    }
    free(samples);
    return result;
}

int main(int argc, char **argv)
{
    const rp1_type_t word = {RP1_TYPE_ID_U32, sizeof(uint32_t)};
    char *end = "";
    long rounds = argc > 1 ? strtol(argv[1], &end, 10) : 1000;
    rp1_t *rp1 = NULL;
    rp1_client_t *client = NULL;
    int code, result = -1;

    if (argc > 2 || *end || rounds < 1 || rounds > 1000000) {
        fprintf(stderr, "usage: ping [rounds, 1 to 1000000]\n");
        return EXIT_FAILURE;
    }
    if ((code = rp1_open(&rp1)))
        failed("rp1_open", code);
    else if ((code = rp1_wait_ready(rp1, rp1_deadline_after_us(STARTUP_TIMEOUT_US))))
        failed("rp1_wait_ready", code);
    else if ((code = rp1_client_open(rp1, "ping", &word, &word, &client)))
        failed("rp1_client_open", code);
    else
        result = run(client, (uint32_t)rounds);

    if ((code = rp1_client_close(client)))
        result = failed("rp1_client_close", code);
    if ((code = rp1_close(rp1)))
        result = failed("rp1_close", code);
    if (result)
        return EXIT_FAILURE;
    printf("EXAMPLE_END name=c-rpc result=PASS\n");
    return EXIT_SUCCESS;
}
