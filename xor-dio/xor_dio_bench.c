// SPDX-License-Identifier: GPL-2.0
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>
#include <sys/ioctl.h>
#include <sys/resource.h>
#include <sys/uio.h>

#define XOR_DIO_SET_TARGET _IOW('X', 1, int)
#define XOR_DIO_FINISH _IO('X', 2)
#define XOR_DIO_RESET _IO('X', 3)

static double now_s(void)
{
	struct timespec ts;
	clock_gettime(CLOCK_MONOTONIC, &ts);
	return ts.tv_sec + ts.tv_nsec / 1e9;
}

static double cpu_s(void)
{
	struct rusage ru;
	getrusage(RUSAGE_SELF, &ru);
	return ru.ru_utime.tv_sec + ru.ru_utime.tv_usec / 1e6 +
	       ru.ru_stime.tv_sec + ru.ru_stime.tv_usec / 1e6;
}

static int splice_all(int in, int out, size_t len)
{
	while (len) {
		ssize_t n = splice(in, NULL, out, NULL, len, 0);
		if (n < 0) {
			if (errno == EINTR)
				continue;
			perror("splice");
			return -1;
		}
		if (!n)
			return -1;
		len -= (size_t)n;
	}
	return 0;
}

static int bench_pwrite(const char *dir, unsigned char *buf, size_t chunk,
			size_t total)
{
	char path[512];
	int fd, ret = 0;
	double t0, t1, c0, c1;
	off_t off = 0;

	snprintf(path, sizeof(path), "%s/xor_dio_pwrite.bin", dir);
	unlink(path);
	fd = open(path, O_RDWR | O_CREAT | O_TRUNC | O_DIRECT, 0600);
	if (fd < 0) {
		perror("open pwrite target");
		return -1;
	}
	c0 = cpu_s();
	t0 = now_s();
	while ((size_t)off < total) {
		size_t want = total - (size_t)off;
		ssize_t n;

		if (want > chunk)
			want = chunk;
		n = pwrite(fd, buf, want, off);
		if (n < 0) {
			if (errno == EINTR)
				continue;
			perror("pwrite");
			ret = -1;
			break;
		}
		if (n == 0) {
			ret = -1;
			break;
		}
		off += n;
	}
	t1 = now_s();
	c1 = cpu_s();
	if (!ret) {
		double mib = total / 1048576.0;
		printf("pwrite_o_direct   %8.2f MiB/s  wall=%.3fs cpu=%.3fs cpu=%.2f ms/MiB\n",
		       mib / (t1 - t0), t1 - t0, c1 - c0,
		       (c1 - c0) * 1000.0 / mib);
	}
	close(fd);
	unlink(path);
	return ret;
}

static int bench_xor(const char *dir, unsigned char *buf, size_t chunk,
		     size_t total, unsigned int pipe_kb)
{
	char path[512];
	int xfd, tfd, pfd[2], ret = 0;
	double t0, t1, c0, c1;
	size_t done = 0;
	struct iovec iov = { .iov_base = buf, .iov_len = chunk };

	snprintf(path, sizeof(path), "%s/xor_dio_bench.bin", dir);
	unlink(path);
	xfd = open("/dev/xor_dio", O_RDWR);
	if (xfd < 0) {
		perror("open /dev/xor_dio");
		return -1;
	}
	tfd = open(path, O_RDWR | O_CREAT | O_TRUNC | O_DIRECT, 0600);
	if (tfd < 0) {
		perror("open xor target");
		close(xfd);
		return -1;
	}
	if (ioctl(xfd, XOR_DIO_SET_TARGET, &tfd) < 0) {
		perror("SET_TARGET");
		close(tfd);
		close(xfd);
		return -1;
	}
	if (pipe(pfd) < 0) {
		perror("pipe");
		close(tfd);
		close(xfd);
		return -1;
	}
	if (fcntl(pfd[1], F_SETPIPE_SZ, (int)(pipe_kb * 1024)) < 0) {
		perror("F_SETPIPE_SZ");
		/* continue with default pipe size */
	}

	c0 = cpu_s();
	t0 = now_s();
	while (done < total) {
		ssize_t n;

		iov.iov_len = (total - done < chunk) ? total - done : chunk;
		n = vmsplice(pfd[1], &iov, 1, 0);
		if (n < 0) {
			if (errno == EINTR)
				continue;
			perror("vmsplice");
			ret = -1;
			break;
		}
		if (!n) {
			ret = -1;
			break;
		}
		if (splice_all(pfd[0], xfd, (size_t)n) < 0) {
			ret = -1;
			break;
		}
		done += (size_t)n;
	}
	if (!ret && ioctl(xfd, XOR_DIO_FINISH) < 0) {
		perror("FINISH");
		ret = -1;
	}
	t1 = now_s();
	c1 = cpu_s();
	if (!ret) {
		double mib = done / 1048576.0;
		printf("xor_dio staging   %8.2f MiB/s  wall=%.3fs cpu=%.3fs cpu=%.2f ms/MiB\n",
		       mib / (t1 - t0), t1 - t0, c1 - c0,
		       (c1 - c0) * 1000.0 / mib);
	}
	ioctl(xfd, XOR_DIO_RESET);
	close(pfd[0]);
	close(pfd[1]);
	close(tfd);
	close(xfd);
	unlink(path);
	return ret;
}

int main(int argc, char **argv)
{
	const char *dir = argc > 1 ? argv[1] : "/mnt/ssd";
	unsigned int chunk_kb = argc > 2 ? (unsigned int)atoi(argv[2]) : 512;
	unsigned int total_mib = argc > 3 ? (unsigned int)atoi(argv[3]) : 256;
	size_t chunk = (size_t)chunk_kb * 1024;
	size_t total = (size_t)total_mib * 1048576;
	unsigned char *buf;
	size_t i;

	if (posix_memalign((void **)&buf, 4096, chunk)) {
		perror("posix_memalign");
		return 1;
	}
	for (i = 0; i < chunk; i++)
		buf[i] = (unsigned char)(i * 7 + 3);
	if (bench_pwrite(dir, buf, chunk, total))
		return 1;
	if (bench_xor(dir, buf, chunk, total, 1024))
		return 1;
	free(buf);
	return 0;
}
