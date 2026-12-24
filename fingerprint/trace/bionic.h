// SPDX-License-Identifier: AGPL-3.0-only
// The few bionic declarations that the tools need; no NDK.
#pragma once
#include <stdarg.h>
#include <stddef.h>
#include <stdint.h>
int printf(const char *, ...); int dprintf(int, const char *, ...); int vdprintf(int, const char *, va_list);
int vsnprintf(char *, size_t, const char *, va_list);
int snprintf(char *, size_t, const char *, ...);
void *memset(void *, int, size_t); void *memcpy(void *, const void *, size_t);
int strcmp(const char *, const char *); char *strstr(const char *, const char *);
void *malloc(size_t); void *calloc(size_t, size_t); void free(void *);
char *getenv(const char *); int atoi(const char *);
long syscall(long, ...); unsigned sleep(unsigned); int usleep(unsigned);
int memfd_create(const char *, unsigned); int ftruncate(int, long); int close(int);
void *mmap(void *, size_t, int, int, int, long); int munmap(void *, size_t);
void *dlopen(const char *, int); void *dlsym(void *, const char *); char *dlerror(void);
int gettid(void); void exit(int) __attribute__((noreturn)); void _exit(int) __attribute__((noreturn));
int *__errno(void); int socketpair(int, int, int, int *);
long read(int, void *, size_t); long write(int, const void *, size_t);
int open(const char *, int, ...); int rename(const char *, const char *); int unlink(const char *); int access(const char *, int);
long lseek(int, long, int); size_t strlen(const char *); int memcmp(const void *, const void *, size_t);
int pthread_create(long *, const void *, void *(*)(void *), void *);
