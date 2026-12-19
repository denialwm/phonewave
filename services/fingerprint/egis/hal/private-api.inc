// Statically linked Sony HAL transport only. No exported QSEEComAPI, no
// request path from the diagnostic caller. The resident object is borrowed.
namespace {
struct Session final : QSEECom_handle {
    static constexpr size_t capacity = 0x2400;
    alignas(64) unsigned char storage[capacity]{};
    pdx::Ref object{};
    Session() { ion_sbuffer = storage; }
    ~Session() {
        explicit_bzero(storage, sizeof storage);
        pdx::drop(object);
    }
};
int attach(QSEECom_handle **p, const char *, const char *name, uint32_t size) {
    if (!p || *p || pdx::stage != 24 || strcmp(name, "keymaster64") || size != Session::capacity)
        return -EPERM;
    pdx::stage = 25;
    auto obj = std::make_unique<Session>();
    if (pdx::lookup(name, obj->object))
        return -ENODEV;
    *p = obj.release();
    return 0;
}
int detach(QSEECom_handle **p) {
    delete static_cast<Session *>(*p);
    *p = nullptr;
    return 0;
}
// Only callable by the compiled Sony HAL in its single initialization step.
// All storage is private to the locked, non-dumpable process.
int transfer(QSEECom_handle *h, const void *send, uint32_t n, void *recv, uint32_t m) {
    using namespace pdx;
    if (!h || stage != 31 || send != h->ion_sbuffer || recv != send || m != Session::capacity ||
        !n || n >= m)
        return -EPERM;
    stage = 32;
    auto *ctx = static_cast<Session *>(h);
    uint32_t offsets[4]{}, wide = 1;
    Param nil{};
    nil.attr = QCOMTEE_OBJREF_INPUT;
    auto *reply = ctx->storage + n;
    Param call[] = {in(send, n),
                    in(reply, m - n),
                    in(offsets, sizeof offsets),
                    in(&wide, 4),
                    out(ctx->storage, n),
                    out(reply, m - n),
                    nil,
                    nil,
                    nil,
                    nil};
    int rc = invoke(ctx->object, 0, call);
    if (rc || call[5].ubuf.size < 12 || call[5].ubuf.size > m - n)
        return -EIO;
    size_t len = call[5].ubuf.size;
    memmove(ctx->storage, reply, len);
    explicit_bzero(ctx->storage + len, m - len);
    int32_t status;
    memcpy(&status, ctx->storage, sizeof status);
    if (status) {
        stage = status == -64 ? 41 : 42;
        return -EACCES;
    }
    uint32_t off, count;
    memcpy(&off, ctx->storage + 4, 4);
    memcpy(&count, ctx->storage + 8, 4);
    if (off < 12 || off > len || count > len - off) {
        stage = 43;
        return -EPROTO;
    }
    stage = 33;
    return 0;
}
} // namespace
const Trustlet::Api &Trustlet::GetApi() {
    static const Api api = {.startApp = attach, .shutdownApp = detach, .sendCmd = transfer};
    return api;
}
