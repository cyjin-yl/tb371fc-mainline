// SPDX-License-Identifier: AGPL-3.0-only
// Our own libion.so: buffers are memfds.
#include "bionic.h"
int ion_open(void) { return memfd_create("ion", 0); }
int ion_close(int fd) { return close(fd); }
int ion_alloc_fd(int fd, size_t len, size_t align, unsigned heap, unsigned flags, int *out)
{
	*out = memfd_create("ionbuf", 0); ftruncate(*out, len);
	dprintf(2, "ION len %zu heap %x flags %x fd %d\n", len, heap, flags, *out); return 0;
}
