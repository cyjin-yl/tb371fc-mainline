# Fingerprint reader: work in progress

Plan and findings: [docs/fingerprint.md](../docs/fingerprint.md).

`qsee-app-test.c` loads the vendor's signed secure-world program, logs which services it asks for, refuses them all, and unloads it. It sends no request to the program. It needs patch 0061 and the files `goodixfp.*` from the tablet's own modem partition in the firmware path.
