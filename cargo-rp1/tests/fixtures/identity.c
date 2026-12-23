/* Independent wire arithmetic. No ID from the header feeds the calculation. */
#include "messages.h"
#ifdef ORIGINAL
#include "shared.h"
_Static_assert(_Generic((OtherPair *)0, Pair *: 1, default: 0), "shared Target");
#endif

_Static_assert(sizeof(rp1_type_t) == 16 && offsetof(rp1_type_t, id) == 0 &&
               offsetof(rp1_type_t, size) == 8, "descriptor ABI");

static uint64_t hash(const char *name)
{
    uint64_t h = UINT64_C(0xcbf29ce484222325);
    while (*name)
        h = (h ^ (unsigned char)*name++) * UINT64_C(0x100000001b3);
    return h;
}

static uint64_t mix(uint64_t h, uint64_t x)
{
    return h * UINT64_C(0x100000001b3) ^ x;
}

#define FIELD(h, id, type, member) mix(mix(h, id), offsetof(type, member))
#define VECTOR(key, type, object, literal, computed) \
    do { \
        _Static_assert(RP1_TYPE_ID_##key == UINT64_C(literal), #key); \
        if ((computed) != UINT64_C(literal) || object.id != UINT64_C(literal) || \
            object.size != sizeof(type)) return __LINE__; \
    } while (0)
#define SCALAR(key, type, ctype, literal) \
    _Static_assert(_Generic((type)0, ctype: 1, default: 0), #type); \
    VECTOR(key, type, type##_type, literal, hash(#type))

int main(void)
{
#ifdef ORIGINAL
    SCALAR(U8, u8, uint8_t, 0x08c48207b56753d8);
    SCALAR(I8, i8, int8_t, 0x08b70a07b55bfd94);
    SCALAR(U16, u16, uint16_t, 0x4d24d3193e7ef3bf);
    SCALAR(I16, i16, int16_t, 0x2aebbf192b3b86fb);
    SCALAR(U32, u32, uint32_t, 0x4d2bdf193e8526d1);
    SCALAR(I32, i32, int32_t, 0x2af2b3192b419145);
    SCALAR(U64, u64, uint64_t, 0x4d35d3193e8d66f2);
    SCALAR(I64, i64, int64_t, 0x2ae1af192b331746);
    SCALAR(F32, f32, float, 0xdd635018ff703544);
    SCALAR(F64, f64, double, 0xdd744c18ff7ea1ab);
    VECTOR(PING, Ping, ping_type, 0x4d2bdf193e8526d1, hash("u32"));
    VECTOR(PONG, Pong, pong_type, 0x4d2bdf193e8526d1, hash("u32"));

    _Static_assert(_Generic((Matrix *)0, uint16_t (*)[2][3]: 1, default: 0), "dimensions");
    _Static_assert(_Generic(&((Batch *)0)->targets, Target (*)[2]: 1, default: 0), "targets");
    _Static_assert(_Generic(&((Batch *)0)->matrix, Matrix *: 1, default: 0), "matrix");
    _Static_assert(_Generic(((Target *)0)->velocity, int32_t: 1, default: 0), "velocity");
    uint64_t h = hash("acme.Target.v1") ^ sizeof(Target);
    h = FIELD(h, hash("i32"), Target, position);
    h = FIELD(h, hash("i32"), Target, velocity);
    VECTOR(TARGET, Target, target_type, 0xe2e69b610c850d35, h);
    uint64_t pair = mix(h, 2);
    uint64_t matrix = mix(mix(hash("u16"), 3), 2);
    VECTOR(PAIR, Pair, pair_type, 0x12e73ae84615710d, pair);
    VECTOR(MATRIX, Matrix, matrix_type, 0x18a2c9737bf56848, matrix);
    h = hash("acme.Batch.v1") ^ sizeof(Batch);
    h = FIELD(h, pair, Batch, targets);
    VECTOR(BATCH, Batch, batch_type, 0xb804b7ab3ada6757, FIELD(h, matrix, Batch, matrix));
    h = hash("identity::Old") ^ sizeof(Pinned);
    VECTOR(PINNED, Pinned, pinned_type, 0xbe92762b37aa3ccb, FIELD(h, hash("u32"), Pinned, field_0));
    h = hash("acme.Target.v2") ^ sizeof(Revised);
    h = FIELD(h, hash("i32"), Revised, field_0);
    VECTOR(REVISED, Revised, revised_type, 0x6c3abad694acbdec, FIELD(h, hash("i32"), Revised, field_1));
    h = hash("acme.Bytes.v1") ^ sizeof(Short);
    h = FIELD(h, mix(hash("u8"), 1), Short, field_0);
    VECTOR(SHORT, Short, short_type, 0x4395fc1fb331d196, FIELD(h, mix(hash("u8"), 3), Short, field_1));
#elif defined(SHIFTED)
    uint64_t h = hash("acme.Bytes.v1") ^ sizeof(Shifted);
    h = FIELD(h, mix(hash("u8"), 2), Shifted, field_0);
    VECTOR(SHIFTED, Shifted, shifted_type, 0x3981701fa8c3fcd7, FIELD(h, mix(hash("u8"), 2), Shifted, field_1));
    h = hash("acme.Target.v1") ^ sizeof(Unsigned);
    h = FIELD(h, hash("u32"), Unsigned, field_0);
    VECTOR(UNSIGNED, Unsigned, unsigned_type, 0xdfd1124a2461e369, FIELD(h, hash("i32"), Unsigned, field_1));
#elif defined(LONGER)
    uint64_t h = hash("acme.Bytes.v1") ^ sizeof(Long);
    h = FIELD(h, mix(hash("u8"), 1), Long, field_0);
    VECTOR(LONG, Long, long_type, 0x1709eede2a389212, FIELD(h, mix(hash("u8"), 4), Long, field_1));
#elif defined(RENAMED)
    uint64_t h = hash("acme.Target.v1") ^ sizeof(Command);
    h = FIELD(h, hash("i32"), Command, field_0);
    VECTOR(COMMAND, Command, command_type, 0xe2e69b610c850d35, FIELD(h, hash("i32"), Command, field_1));
#else
#error "select a schema"
#endif
    return 0;
}
