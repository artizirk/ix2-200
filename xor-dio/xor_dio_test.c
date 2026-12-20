// SPDX-License-Identifier: GPL-2.0
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <sys/ioctl.h>
#include <sys/stat.h>
#include <sys/types.h>

#define XOR_DIO_SET_TARGET _IOW('X', 1, int)
#define XOR_DIO_FINISH _IO('X', 2)
#define XOR_DIO_RESET _IO('X', 3)

static unsigned char *src;
static size_t src_len;

static int write_all(int fd, const void *buf, size_t len)
{
	const unsigned char *p = buf;
	while (len) {
		ssize_t n = write(fd, p, len);
		if (n < 0) {
			if (errno == EINTR)
				continue;
			return -1;
		}
		p += n;
		len -= (size_t)n;
	}
	return 0;
}

static int read_full(int fd, void *buf, size_t len)
{
	unsigned char *p = buf;
	while (len) {
		ssize_t n = read(fd, p, len);
		if (n < 0) {
			if (errno == EINTR)
				continue;
			return -1;
		}
		if (!n)
			return -1;
		p += n;
		len -= (size_t)n;
	}
	return 0;
}

static void fill_pattern(size_t len)
{
	size_t i;
	src_len = len;
	src = malloc(len);
	if (!src) {
		perror("malloc");
		exit(1);
	}
	for (i = 0; i < len; i++)
		src[i] = (unsigned char)((i * 131 + 17) ^ (i >> 8));
}

static int verify_file(const char *path, size_t len)
{
	unsigned char *buf = malloc(len);
	int fd = open(path, O_RDONLY);
	size_t i;
	int bad = -1;

	if (fd < 0 || !buf) {
		perror("verify open/malloc");
		return -1;
	}
	if (read_full(fd, buf, len) < 0) {
		perror("verify read");
		close(fd);
		free(buf);
		return -1;
	}
	for (i = 0; i < len; i++) {
		if (buf[i] != src[i]) {
			bad = (int)i;
			break;
		}
	}
	if (bad >= 0)
		fprintf(stderr, "verify mismatch at %d: got %02x expected %02x\n",
			bad, buf[bad], src[bad]);
	close(fd);
	free(buf);
	return bad >= 0 ? -1 : 0;
}

static int run_case(const char *name, const char *dir, size_t len,
		    int use_unaligned_pipe, int cross_page_tiny)
{
	char path[512];
	int xfd, tfd, pfd[2];
	size_t off = 0;
	size_t chunk_seed = 1;
	int ret = -1;

	snprintf(path, sizeof(path), "%s/xor_dio_%s", dir, name);
	unlink(path);
	fill_pattern(len);

	xfd = open("/dev/xor_dio", O_RDWR);
	if (xfd < 0) {
		perror("open /dev/xor_dio");
		return -1;
	}
	tfd = open(path, O_RDWR | O_CREAT | O_TRUNC | O_DIRECT, 0600);
	if (tfd < 0) {
		perror("open target");
		close(xfd);
		return -1;
	}
	if (ioctl(xfd, XOR_DIO_SET_TARGET, &tfd) < 0) {
		perror("SET_TARGET");
		goto out;
	}
	if (pipe(pfd) < 0) {
		perror("pipe");
		goto out;
	}

	if (cross_page_tiny) {
		/* Put 4000 bytes into staging via write_iter, then splice a
		 * 300-byte pipe buffer: the legacy 4 KiB boundary split makes
		 * a 96-byte tiny piece + 204-byte XOR chunk. With a contiguous
		 * CMA staging buffer the 300-byte segment is now one chunk.
		 */
		size_t first = 4000;
		if (first > len)
			first = len;
		if (write_all(xfd, src, first) < 0) {
			perror("write_iter");
			goto close_pipe;
		}
		off = first;
	}

	while (off < len) {
		size_t chunk;
		size_t left;

		if (cross_page_tiny && off == 4000) {
			chunk = 300;
		} else if (use_unaligned_pipe) {
			chunk_seed = chunk_seed * 1103515245u + 12345u;
			chunk = 1 + (chunk_seed % 7000);
		} else {
			chunk = 64 * 1024;
		}
		if (chunk > len - off)
			chunk = len - off;
		if (chunk > 64 * 1024)
			chunk = 64 * 1024;

		if (chunk < 128) {
			if (write_all(xfd, src + off, chunk) < 0) {
				perror("write_iter tiny");
				goto close_pipe;
			}
			off += chunk;
			continue;
		}

		if (write_all(pfd[1], src + off, chunk) < 0) {
			perror("pipe write");
			goto close_pipe;
		}
		if (use_unaligned_pipe && chunk > 32) {
			/* Advance pipe buffer offset by a few bytes; the
			 * skipped bytes must be fed to the device via write().
			 */
			size_t skip = (chunk_seed >> 4) % 29 + 1;
			unsigned char tmp[32];
			if (read_full(pfd[0], tmp, skip) < 0) {
				perror("pipe skip read");
				goto close_pipe;
			}
			if (write_all(xfd, tmp, skip) < 0) {
				perror("write_iter skip");
				goto close_pipe;
			}
			off += skip;
			chunk -= skip;
		}
		left = chunk;
		while (left) {
			ssize_t n = splice(pfd[0], NULL, xfd, NULL, left, 0);
			if (n < 0) {
				if (errno == EINTR)
					continue;
				perror("splice pipe->xor_dio");
				goto close_pipe;
			}
			if (n == 0) {
				fprintf(stderr, "splice returned 0\n");
				goto close_pipe;
			}
			left -= (size_t)n;
		}
		off += chunk;
	}
	close(pfd[0]);
	close(pfd[1]);

	if (ioctl(xfd, XOR_DIO_FINISH) < 0) {
		perror("FINISH");
		goto out;
	}
	if (ftruncate(tfd, (off_t)len) < 0) {
		perror("ftruncate");
		goto out;
	}
	if (fsync(tfd) < 0) {
		perror("fsync");
		goto out;
	}
	if (verify_file(path, len) < 0) {
		fprintf(stderr, "CASE %s FAILED verify\n", name);
		goto out;
	}
	if (ioctl(xfd, XOR_DIO_RESET) < 0) {
		perror("RESET");
		goto out;
	}
	printf("CASE %-24s %7zu bytes OK\n", name, len);
	ret = 0;

close_pipe:
	if (ret) {
		close(pfd[0]);
		close(pfd[1]);
	}
out:
	close(tfd);
	close(xfd);
	unlink(path);
	free(src);
	return ret;
}

int main(int argc, char **argv)
{
	const char *dir = argc > 1 ? argv[1] : "/mnt/ssd";
	int fail = 0;

	if (argc > 3)
		return run_case(argv[2], dir, strtoul(argv[3], NULL, 0), 0, 0);
	fail += run_case("aligned_64k", dir, 65536, 0, 0);
	fail += run_case("unaligned_chunks", dir, 300000, 1, 0);
	fail += run_case("tail_12345", dir, 12345, 0, 0);
	fail += run_case("cross_page_tiny", dir, 5000, 0, 1);
	fail += run_case("multi_batch", dir, 1200000, 1, 0);
	return fail ? 1 : 0;
}
