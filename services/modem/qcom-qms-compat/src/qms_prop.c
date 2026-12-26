// Verify Bionic itself can read the isolated service manager readiness property.
extern int __system_property_get(const char *, char *);
extern void _exit(int) __attribute__((noreturn));
void _start(void)
{
    char buf[96] = {0};
    int n = __system_property_get("servicemanager.ready", buf);
    _exit(n == 4 && buf[0] == 't' && buf[1] == 'r' && buf[2] == 'u' && buf[3] == 'e' ? 0 : 1);
}
