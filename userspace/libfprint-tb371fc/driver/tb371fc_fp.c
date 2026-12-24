/* SPDX-License-Identifier: LGPL-2.1-or-later */
/*
 * libfprint driver for the fingerprint reader of the Lenovo TB371FC.
 *
 * A program in the secure world of the processor reads the sensor, stores the
 * fingers (sealed, as files that we keep for it) and compares them. For
 * libfprint this is a sensor with storage that matches by itself. A print
 * holds only the number that the program gave the finger.
 */
#define FP_COMPONENT "tb371fc_fp"

#include <errno.h>
#include <glib-unix.h>

#include "drivers_api.h"
#include "tbfp.h"

struct _FpiDeviceTb371fcFp
{
  FpDevice     parent;
  struct tbfp *fp;
  guint        source;
  gint         stage;
};

G_DECLARE_FINAL_TYPE (FpiDeviceTb371fcFp, fpi_device_tb371fc_fp, FPI, DEVICE_TB371FC_FP, FpDevice)
G_DEFINE_TYPE (FpiDeviceTb371fcFp, fpi_device_tb371fc_fp, FP_TYPE_DEVICE)

static const FpIdEntry id_table[] = {
  { .udev_types = FPI_DEVICE_UDEV_SUBTYPE_MISC, .misc_name = "tb371fc-fp" },
  { .udev_types = 0 }
};

static void
log_line (const char *text)
{
  fp_dbg ("%s", text);
}

static GError *
make_error (int r, const char *what)
{
  if (r < 0)
    return fpi_device_error_new_msg (r == -EBUSY ? FP_DEVICE_ERROR_BUSY : FP_DEVICE_ERROR_GENERAL,
                                     "%s: %s", what, g_strerror (-r));
  return fpi_device_error_new_msg (FP_DEVICE_ERROR_PROTO, "%s: error %d of the sensor's program", what, r);
}

/* ---- prints ---- */

static FpPrint *
print_new (FpDevice *dev, guint32 finger)
{
  FpPrint *print = fp_print_new (dev);

  fpi_print_set_type (print, FPI_PRINT_RAW);
  fpi_print_set_device_stored (print, TRUE);
  g_object_set (print, "fpi-data", g_variant_new_uint32 (finger), NULL);
  return g_object_ref_sink (print);
}

static gboolean
print_finger (FpPrint *print, guint32 *finger)
{
  g_autoptr(GVariant) data = NULL;

  g_object_get (print, "fpi-data", &data, NULL);
  if (!data || !g_variant_is_of_type (data, G_VARIANT_TYPE_UINT32))
    return FALSE;
  *finger = g_variant_get_uint32 (data);
  return *finger != 0;
}

/* ---- actions that wait for a finger ---- */

static void
stop_waiting (FpiDeviceTb371fcFp *self)
{
  g_clear_handle_id (&self->source, g_source_remove);
  fpi_device_report_finger_status (FP_DEVICE (self), FP_FINGER_STATUS_NONE);
}

/* takes error */
static void
fail (FpiDeviceTb371fcFp *self, GError *error)
{
  stop_waiting (self);
  tbfp_cancel (self->fp);
  fpi_device_action_error (FP_DEVICE (self), error);
}

static void
enrolled (FpiDeviceTb371fcFp *self, guint32 finger)
{
  FpDevice *dev = FP_DEVICE (self);
  FpPrint *print = NULL;
  int r;

  stop_waiting (self);
  r = tbfp_enroll_save (self->fp, finger);
  if (r)
    {
      fpi_device_enroll_complete (dev, NULL, make_error (r, "saving the finger"));
      return;
    }

  fpi_device_get_enroll_data (dev, &print);
  fpi_print_set_type (print, FPI_PRINT_RAW);
  fpi_print_set_device_stored (print, TRUE);
  g_object_set (print, "fpi-data", g_variant_new_uint32 (finger), NULL);
  fpi_device_enroll_complete (dev, g_object_ref (print), NULL);
}

static void
enroll_image (FpiDeviceTb371fcFp *self, const struct tbfp_event *ev)
{
  FpDevice *dev = FP_DEVICE (self);

  if (ev->error)
    {
      FpDeviceRetry why = ev->error == TBFP_TOO_FAST ? FP_DEVICE_RETRY_TOO_SHORT :
                          ev->error == TBFP_DUPLICATE_AREA ? FP_DEVICE_RETRY_REMOVE_FINGER :
                          FP_DEVICE_RETRY_GENERAL;

      fpi_device_enroll_progress (dev, self->stage, NULL, fpi_device_retry_new (why));
      return;
    }

  /* The program decides when it has enough. So far this was always after the 20th sample. */
  if (ev->finger || self->stage < TBFP_STAGES - 1)
    fpi_device_enroll_progress (dev, ++self->stage, NULL, NULL);
  if (ev->finger)
    enrolled (self, ev->finger);
}

static void
compared (FpiDeviceTb371fcFp *self, const struct tbfp_event *ev)
{
  FpDevice *dev = FP_DEVICE (self);
  gboolean verify = fpi_device_get_current_action (dev) == FPI_DEVICE_ACTION_VERIFY;
  g_autoptr(FpPrint) scan = ev->finger ? print_new (dev, ev->finger) : NULL;
  GError *retry = NULL;

  if (!ev->finger && ev->error != TBFP_NOT_MATCH && ev->error != TBFP_MATCH_RETRY)
    retry = fpi_device_retry_new (ev->error == TBFP_TOO_FAST ? FP_DEVICE_RETRY_TOO_SHORT : FP_DEVICE_RETRY_GENERAL);

  stop_waiting (self);
  tbfp_cancel (self->fp);

  if (verify)
    {
      FpPrint *wanted = NULL;
      guint32 finger = 0;
      gboolean same;

      fpi_device_get_verify_data (dev, &wanted);
      same = ev->finger && print_finger (wanted, &finger) && finger == ev->finger;
      fpi_device_verify_report (dev, retry ? FPI_MATCH_ERROR : same ? FPI_MATCH_SUCCESS : FPI_MATCH_FAIL,
                                g_steal_pointer (&scan), retry);
      fpi_device_verify_complete (dev, NULL);
    }
  else
    {
      GPtrArray *prints = NULL;
      FpPrint *match = NULL;
      guint i;

      fpi_device_get_identify_data (dev, &prints);
      for (i = 0; ev->finger && i < prints->len && !match; i++)
        {
          guint32 finger;

          if (print_finger (g_ptr_array_index (prints, i), &finger) && finger == ev->finger)
            match = g_ptr_array_index (prints, i);
        }
      fpi_device_identify_report (dev, match, g_steal_pointer (&scan), retry);
      fpi_device_identify_complete (dev, NULL);
    }
}

static gboolean
interrupt_cb (gint fd, GIOCondition condition, gpointer data)
{
  FpiDeviceTb371fcFp *self = data;
  FpDevice *dev = FP_DEVICE (self);
  struct tbfp_event ev;
  int r = condition & (G_IO_ERR | G_IO_HUP | G_IO_NVAL) ? -EIO : tbfp_interrupt (self->fp, &ev);

  if (r)
    {
      fail (self, make_error (r, "reading the sensor"));
      return G_SOURCE_REMOVE;
    }

  if (ev.down || ev.up)
    fpi_device_report_finger_status_changes (dev,
                                             ev.down ? FP_FINGER_STATUS_PRESENT : FP_FINGER_STATUS_NONE,
                                             ev.down ? FP_FINGER_STATUS_NONE : FP_FINGER_STATUS_PRESENT);
  if (ev.image)
    {
      if (fpi_device_get_current_action (dev) == FPI_DEVICE_ACTION_ENROLL)
        enroll_image (self, &ev);
      else
        compared (self, &ev);
    }

  return self->source ? G_SOURCE_CONTINUE : G_SOURCE_REMOVE;
}

static void
wait_for_finger (FpDevice *dev)
{
  FpiDeviceTb371fcFp *self = FPI_DEVICE_TB371FC_FP (dev);
  gboolean enroll = fpi_device_get_current_action (dev) == FPI_DEVICE_ACTION_ENROLL;
  int r = enroll ? tbfp_enroll (self->fp) : tbfp_auth (self->fp);

  if (r)
    {
      fpi_device_action_error (dev, make_error (r, "waiting for a finger"));
      return;
    }
  self->stage = 0;
  self->source = g_unix_fd_add (tbfp_fd (self->fp), G_IO_IN, interrupt_cb, self);
  fpi_device_report_finger_status (dev, FP_FINGER_STATUS_NEEDED);
}

static void
cancel (FpDevice *dev)
{
  FpiDeviceTb371fcFp *self = FPI_DEVICE_TB371FC_FP (dev);

  if (self->source)
    fail (self, g_error_new_literal (G_IO_ERROR, G_IO_ERROR_CANCELLED, "Cancelled"));
}

/* ---- storage ---- */

static void
list (FpDevice *dev)
{
  FpiDeviceTb371fcFp *self = FPI_DEVICE_TB371FC_FP (dev);
  g_autoptr(GPtrArray) prints = g_ptr_array_new_with_free_func (g_object_unref);
  guint32 fingers[TBFP_MAX_FINGERS];
  guint i, n;
  int r = tbfp_list (self->fp, fingers, &n);

  if (r)
    {
      fpi_device_list_complete (dev, NULL, make_error (r, "listing the fingers"));
      return;
    }
  for (i = 0; i < n; i++)
    g_ptr_array_add (prints, print_new (dev, fingers[i]));
  fpi_device_list_complete (dev, g_steal_pointer (&prints), NULL);
}

static void
delete (FpDevice *dev)
{
  FpiDeviceTb371fcFp *self = FPI_DEVICE_TB371FC_FP (dev);
  guint32 fingers[TBFP_MAX_FINGERS], finger;
  FpPrint *print = NULL;
  guint i, n;
  int r;

  fpi_device_get_delete_data (dev, &print);
  if (!print_finger (print, &finger))
    {
      fpi_device_delete_complete (dev, fpi_device_error_new (FP_DEVICE_ERROR_DATA_INVALID));
      return;
    }
  r = tbfp_list (self->fp, fingers, &n);
  for (i = 0; !r && i < n && fingers[i] != finger; i++)
    ;
  if (!r && i == n)
    {
      fpi_device_delete_complete (dev, fpi_device_error_new (FP_DEVICE_ERROR_DATA_NOT_FOUND));
      return;
    }
  if (!r)
    r = tbfp_remove (self->fp, finger);
  fpi_device_delete_complete (dev, r ? make_error (r, "removing the finger") : NULL);
}

static void
clear_storage (FpDevice *dev)
{
  FpiDeviceTb371fcFp *self = FPI_DEVICE_TB371FC_FP (dev);
  guint32 fingers[TBFP_MAX_FINGERS];
  guint i, n;
  int r = tbfp_list (self->fp, fingers, &n);

  for (i = 0; !r && i < n; i++)
    r = tbfp_remove (self->fp, fingers[i]);
  fpi_device_clear_storage_complete (dev, r ? make_error (r, "removing the fingers") : NULL);
}

/* ---- open and close ---- */

static void
open_thread (GTask *task, gpointer source, gpointer path, GCancellable *cancellable)
{
  const char *store = g_getenv ("TB371FC_FP_STORE");
  struct tbfp *fp = NULL;
  int r = tbfp_open (&fp, path, store ? store : TBFP_STORE, TBFP_PARAMS);

  if (r)
    g_task_return_error (task, make_error (r, "starting the sensor"));
  else
    g_task_return_pointer (task, fp, (GDestroyNotify) tbfp_close);
}

static void
open_done (GObject *source, GAsyncResult *result, gpointer data)
{
  FpiDeviceTb371fcFp *self = FPI_DEVICE_TB371FC_FP (source);
  GError *error = NULL;

  self->fp = g_task_propagate_pointer (G_TASK (result), &error);
  fpi_device_open_complete (FP_DEVICE (self), error);
}

/* takes about a second: the program checks the sensor and its files */
static void
dev_open (FpDevice *dev)
{
  g_autoptr(GTask) task = g_task_new (dev, NULL, open_done, NULL);

  tbfp_log = log_line;
  g_task_set_task_data (task, g_strdup (fpi_device_get_udev_data (dev, FPI_DEVICE_UDEV_SUBTYPE_MISC)), g_free);
  g_task_run_in_thread (task, open_thread);
}

static void
dev_close (FpDevice *dev)
{
  FpiDeviceTb371fcFp *self = FPI_DEVICE_TB371FC_FP (dev);

  g_clear_handle_id (&self->source, g_source_remove);
  g_clear_pointer (&self->fp, tbfp_close);
  fpi_device_close_complete (dev, NULL);
}

static void
fpi_device_tb371fc_fp_init (FpiDeviceTb371fcFp *self)
{
}

static void
fpi_device_tb371fc_fp_class_init (FpiDeviceTb371fcFpClass *klass)
{
  FpDeviceClass *dev_class = FP_DEVICE_CLASS (klass);

  dev_class->id = FP_COMPONENT;
  dev_class->full_name = "Lenovo TB371FC fingerprint reader";
  dev_class->type = FP_DEVICE_TYPE_UDEV;
  dev_class->id_table = id_table;
  dev_class->scan_type = FP_SCAN_TYPE_PRESS;
  dev_class->nr_enroll_stages = TBFP_STAGES;
  dev_class->temp_hot_seconds = -1;

  dev_class->open = dev_open;
  dev_class->close = dev_close;
  dev_class->enroll = wait_for_finger;
  dev_class->verify = wait_for_finger;
  dev_class->identify = wait_for_finger;
  dev_class->cancel = cancel;
  dev_class->list = list;
  dev_class->delete = delete;
  dev_class->clear_storage = clear_storage;

  fpi_device_class_auto_initialize_features (dev_class);
}
