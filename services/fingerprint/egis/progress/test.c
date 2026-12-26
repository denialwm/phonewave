// Host harness for the original and patched fprintd callbacks. No sensor access.
#include <gio/gio.h>
#include <fprint.h>
#include <assert.h>
typedef struct {
  FpDevice *dev;
  GCancellable *current_cancellable;
  int total, passed, retries, duplicates, started, stopped, attempts;
} FprintDevice;
typedef FprintDevice FprintDevicePrivate;
typedef FprintDevice FprintDBusDevice;
static const char *driver, *device_id;
enum { EMPTY, DUPLICATE, RETRY };
static int result;
static void identify (FpPrint **match, GError **error) {
  if (result == DUPLICATE)
    *match = (FpPrint *)g_object_new (G_TYPE_OBJECT, NULL);
  if (result == RETRY)
    g_set_error_literal (error, FP_DEVICE_RETRY, FP_DEVICE_RETRY_TOO_SHORT, "retry");
}
static void record (FprintDevice *r, const char *name, gboolean done) {
  if (!strcmp (name, "enroll-stage-passed")) { assert (!done); r->passed++; }
  else if (!strcmp (name, "enroll-duplicate")) { assert (done); r->duplicates++; }
  else { assert (!done && !strcmp (name, "enroll-swipe-too-short")); r->retries++; }
}
GQuark fp_device_error_quark (void) { return g_quark_from_static_string ("device-error"); }
GQuark fp_device_retry_quark (void) { return g_quark_from_static_string ("device-retry"); }
#define fprint_device_get_instance_private(r) (r)
#define FPRINT_DBUS_DEVICE(r) (r)
#define fp_device_get_driver(d) driver
#define fp_device_get_device_id(d) device_id
#define fp_device_get_name(d) "test"
#define fp_device_has_feature(d, f) ((f) == FP_DEVICE_FEATURE_IDENTIFY)
#define fp_device_get_nr_enroll_stages(d) 20
#define fprint_dbus_device_set_num_enroll_stages(d, n) ((d)->total = (n))
#define fp_device_identify_finish(d, res, m, f, e) identify (m, e)
#define load_all_prints(r) g_ptr_array_new ()
#define fp_device_identify(d, a, c, x, y, z, cb, r) ((r)->attempts++)
#define stoppable_action_completed(r) ((r)->stopped++)
#define enroll_start(r) ((r)->started++)
#define g_signal_emit(r, signal, id, name, done) record (r, name, done)
#include "handlers.h"
static void run (int extra) {
  FprintDevice r = {0};
  on_nr_enroll_stages_changed (&r, NULL, r.dev);
  result = EMPTY;
  enroll_identify_cb (r.dev, NULL, &r);
  assert (r.total == 20 + extra && r.passed == extra && r.started == 1);
  g_print ("%s %s before contact %d/%d\n", driver, device_id, r.passed, r.total);
  g_autoptr(GError) retry = g_error_new_literal (FP_DEVICE_RETRY, FP_DEVICE_RETRY_TOO_SHORT, "retry");
  enroll_progress_cb (r.dev, 0, NULL, &r, retry);
  assert (r.retries == 1 && r.passed == extra);
  for (int i = 1; i <= 20; i++) {
    enroll_progress_cb (r.dev, i, NULL, &r, NULL);
    assert (r.passed == MIN (i, 19) + extra);
  }
  assert (r.passed == r.total - 1);
  assert (!strcmp (enroll_result_to_name (TRUE, TRUE, NULL), "enroll-completed"));
  assert (!strcmp (enroll_result_to_name (TRUE, FALSE, NULL), "enroll-failed"));
  r = (FprintDevice){0};
  result = RETRY;
  enroll_identify_cb (r.dev, NULL, &r);
  assert (r.retries == 1 && r.attempts == 1 && !r.started && !r.passed);
  result = DUPLICATE;
  enroll_identify_cb (r.dev, NULL, &r);
  assert (r.duplicates == 1 && r.stopped == 1 && !r.started && !r.passed);
}
int main (int argc, char **argv) {
  assert (argc == 2);
  driver = "uff"; device_id = "pdx234-egis";
  run (!strcmp (argv[1], "stock"));
  device_id = "other"; run (1);
  driver = "other"; device_id = "pdx234-egis"; run (1);
}
