/* SPDX-License-Identifier: LGPL-2.1-or-later */
/*
 * tb371fc-fp-adopt                list the fingers of the sensor's program
 * tb371fc-fp-adopt USER FINGER    give USER the one finger that fprintd does not know
 *
 * For fingers that were enrolled without fprintd. FINGER is a name as fprintd
 * uses it, such as right-index-finger. The program does not know which finger
 * it is, and neither does this tool: the name is only a label.
 * fprintd must not use the sensor at the same time (systemctl stop fprintd).
 */
#include <errno.h>
#include <pwd.h>
#include <string.h>
#include <sys/stat.h>
#include <glib/gstdio.h>
#include <libfprint-2/fprint.h>

static const char *const names[] = {
  NULL, "left-thumb", "left-index-finger", "left-middle-finger", "left-ring-finger", "left-little-finger",
  "right-thumb", "right-index-finger", "right-middle-finger", "right-ring-finger", "right-little-finger",
};

/* the prints that fprintd has for this sensor, of all users */
static void
remove_known (GPtrArray *prints, const char *state, FpDevice *dev)
{
  g_autoptr(GDir) users = g_dir_open (state, 0, NULL);
  const char *user;

  while (users && (user = g_dir_read_name (users)))
    for (int f = 1; f < (int) G_N_ELEMENTS (names); f++)
      {
        g_autofree char *file = g_strdup_printf ("%s/%s/%s/%s/%x", state, user, fp_device_get_driver (dev),
                                                 fp_device_get_device_id (dev), f);
        g_autofree char *data = NULL;
        g_autoptr(FpPrint) print = NULL;
        gsize len;
        guint i;

        if (!g_file_get_contents (file, &data, &len, NULL) ||
            !(print = fp_print_deserialize ((guchar *) data, len, NULL)))
          continue;
        g_print ("%s has %s\n", user, names[f]);
        if (g_ptr_array_find_with_equal_func (prints, print, (GEqualFunc) fp_print_equal, &i))
          g_ptr_array_remove_index (prints, i);
      }
}

static int
adopt (FpDevice *dev, const char *user, const char *finger, const char *state, GError **error)
{
  g_autoptr(GPtrArray) prints = fp_device_list_prints_sync (dev, NULL, error);
  g_autofree char *dir = NULL, *file = NULL;
  g_autofree guchar *data = NULL;
  FpPrint *print;
  gsize len;
  int f;

  if (!prints)
    return 1;
  g_print ("%u in the sensor's program\n", prints->len);
  remove_known (prints, state, dev);
  g_print ("%u of them not known to fprintd\n", prints->len);
  if (!user)
    return 0;

  for (f = G_N_ELEMENTS (names) - 1; f && strcmp (names[f], finger); f--)
    ;
  if (!f || !getpwnam (user) || strchr (user, '/'))
    {
      g_printerr ("no such user or finger\n");
      return 1;
    }
  if (prints->len != 1)
    {
      g_printerr ("there must be exactly one unknown finger\n");
      return 1;
    }

  dir = g_build_filename (state, user, fp_device_get_driver (dev), fp_device_get_device_id (dev), NULL);
  file = g_strdup_printf ("%s/%x", dir, f);
  if (g_file_test (file, G_FILE_TEST_EXISTS))
    {
      g_printerr ("%s already has a %s\n", user, finger);
      return 1;
    }
  print = g_ptr_array_index (prints, 0);
  fp_print_set_username (print, user);
  fp_print_set_finger (print, f);
  if (!fp_print_serialize (print, &data, &len, error))
    return 1;
  if (g_mkdir_with_parents (dir, 0700))
    {
      g_printerr ("%s: %s\n", dir, g_strerror (errno));
      return 1;
    }
  if (!g_file_set_contents_full (file, (char *) data, len, G_FILE_SET_CONTENTS_CONSISTENT, 0600, error))
    return 1;
  g_print ("%s now has %s\n", user, finger);
  return 0;
}

int
main (int argc, char **argv)
{
  const char *state = g_getenv ("STATE_DIRECTORY") ? g_getenv ("STATE_DIRECTORY") : "/var/lib/fprint";
  g_autoptr(FpContext) ctx = fp_context_new ();
  g_autoptr(GError) error = NULL;
  GPtrArray *devices = fp_context_get_devices (ctx);
  FpDevice *dev = NULL;
  int ret;

  if (argc != 1 && argc != 3)
    {
      g_printerr ("usage: %s [USER FINGER]\n", argv[0]);
      return 2;
    }
  for (guint i = 0; i < devices->len; i++)
    if (!strcmp (fp_device_get_driver (g_ptr_array_index (devices, i)), "tb371fc_fp"))
      dev = g_ptr_array_index (devices, i);
  if (!dev)
    {
      g_printerr ("no sensor\n");
      return 1;
    }
  if (!fp_device_open_sync (dev, NULL, &error))
    {
      g_printerr ("%s\n", error->message);
      return 1;
    }
  ret = adopt (dev, argc == 3 ? argv[1] : NULL, argc == 3 ? argv[2] : NULL, state, &error);
  if (error)
    g_printerr ("%s\n", error->message);
  fp_device_close_sync (dev, NULL, NULL);
  return ret;
}
