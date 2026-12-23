// SPDX-License-Identifier: GPL-2.0
/*
 * xor_dio - splice sink that gathers pipe/skb pages into double-buffered
 * CMA-backed, physically contiguous staging buffers using the Kirkwood/Orion
 * XOR DMA engine, then submits them asynchronously to an O_DIRECT file via
 * call_write_iter().
 *
 * Each open context owns two staging_kb CMA buffers (default 2 x 512 KiB):
 * while SATA DMA flushes buffer A via async O_DIRECT write_iter, userspace
 * can splice more TCP pages and run mv_xor DMA into buffer B. At most one
 * write_iter is kept in flight per context to preserve strict file-offset
 * ordering on ext4 and XFS.
 */

#include <linux/module.h>
#include <linux/kernel.h>
#include <linux/fs.h>
#include <linux/miscdevice.h>
#include <linux/uaccess.h>
#include <linux/uio.h>
#include <linux/splice.h>
#include <linux/pipe_fs_i.h>
#include <linux/dmaengine.h>
#include <linux/dma-mapping.h>
#include <linux/platform_data/dma-mv_xor.h>
#include <linux/bio.h>
#include <linux/gfp.h>
#include <linux/mm.h>
#include <linux/file.h>
#include <linux/mutex.h>
#include <linux/completion.h>
#include <linux/slab.h>
#include <linux/ioctl.h>
#include <linux/string.h>
#include <linux/pfn.h>
#include <linux/delay.h>
#include <net/page_pool/helpers.h>

#define XOR_DIO_NAME "xor_dio"

#define XOR_DIO_IOC_MAGIC 'X'
#define XOR_DIO_SET_TARGET _IOW(XOR_DIO_IOC_MAGIC, 1, __s32)
#define XOR_DIO_FINISH _IO(XOR_DIO_IOC_MAGIC, 2)
#define XOR_DIO_RESET _IO(XOR_DIO_IOC_MAGIC, 3)

#define XD_ALIGN PAGE_SIZE
#define XD_MAX_BUFS 3
#define XD_MAX_SEGS 1024
#define XD_MAX_CHUNKS 1024
#define XD_MAX_TINIES 1024
#define XD_MAX_STAGING_PAGES 512
#define XD_MIN_STAGING_PAGES 16
#define XD_XOR_TIMEOUT_MS 3000
#define XD_EBUSY_RETRIES 40

static unsigned int staging_kb = 512;
module_param(staging_kb, uint, 0444);
MODULE_PARM_DESC(staging_kb, "per-buffer CMA staging size in KiB (default 512, max 2048)");

static unsigned int max_inflight = 1;
module_param(max_inflight, uint, 0444);
MODULE_PARM_DESC(max_inflight, "max concurrent async O_DIRECT write_iters per context (1 or 2, default 1)");

static bool trust_pp_pages;
module_param(trust_pp_pages, bool, 0444);
MODULE_PARM_DESC(trust_pp_pages,
	"opt-in: reuse page_pool DMA addresses without source cache clean (unsafe with kTLS/CPU-modified RX pages)");

struct xd_seg {
	struct page *page;
	u32 off;
	u32 len;
	u32 dst_off;
};

struct xd_chunk {
	struct page *src_head;
	u32 src_off;		/* offset from src_head */
	u32 len;
	u32 dst_off;
	dma_addr_t src_dma;
	bool mapped;
};

struct xd_tiny {
	struct page *src_head;
	u32 src_off;
	u32 dst_off;
	u32 len;
};

struct xd_buf {
	void *vaddr;
	dma_addr_t dma;
	struct page *page0;
	struct bio_vec *bvecs;
	u32 filled;

	struct kiocb iocb;
	struct completion io_done;
	long io_res;
	u32 io_expected;
	u64 submit_seq;
	bool io_inflight;
};

struct xor_dio_ctx {
	struct mutex lock;
	struct file *target;
	loff_t file_pos;
	u64 stream_len;

	struct xd_buf bufs[XD_MAX_BUFS];
	u32 num_bufs;
	u32 max_inflight;
	u32 cur_buf;
	u64 next_submit_seq;
	u32 staging_pages_nr;
	u32 staging_size;

	struct xd_seg *segs;
	u32 nsegs;
	u32 batch_bytes;
	struct xd_chunk *chunks;
	u32 nchunks;
	struct xd_tiny *tinies;
	u32 ntinies;
	struct mv_xor_memcpy_op *ops;

	struct completion xor_done;
	bool poisoned;
	bool dma_poisoned;
	bool module_ref_held;
};

static struct dma_chan *xor_chans[2];
static struct device *xor_devs[2];
static struct mutex xor_locks[2];
static int xor_nchans;
static atomic_t xor_chan_rr = ATOMIC_INIT(0);

static void xor_dio_cb(void *param)
{
	struct xor_dio_ctx *ctx = param;

	complete(&ctx->xor_done);
}

static void xor_dio_io_complete(struct kiocb *iocb, long ret)
{
	struct xd_buf *buf = container_of(iocb, struct xd_buf, iocb);

	kiocb_end_write(iocb);
	buf->io_res = ret;
	complete(&buf->io_done);
}

static int wait_buf_io(struct xor_dio_ctx *ctx, struct xd_buf *buf)
{
	long res;

	if (!buf->io_inflight)
		return 0;

	wait_for_completion(&buf->io_done);
	buf->io_inflight = false;
	res = buf->io_res;
	if (res != (long)buf->io_expected) {
		ctx->poisoned = true;
		return res < 0 ? (int)res : -EIO;
	}
	return 0;
}

static int wait_all_io(struct xor_dio_ctx *ctx)
{
	u32 i;
	int err = 0;

	for (i = 0; i < ctx->num_bufs; i++) {
		int r = wait_buf_io(ctx, &ctx->bufs[i]);

		if (r && !err)
			err = r;
	}
	return err;
}

static int wait_inflight_limit(struct xor_dio_ctx *ctx)
{
	while (1) {
		u32 i, cnt = 0;
		struct xd_buf *oldest = NULL;

		for (i = 0; i < ctx->num_bufs; i++) {
			struct xd_buf *b = &ctx->bufs[i];

			if (b->io_inflight) {
				cnt++;
				if (!oldest || b->submit_seq < oldest->submit_seq)
					oldest = b;
			}
		}
		if (cnt < ctx->max_inflight || !oldest)
			return 0;
		{
			int err = wait_buf_io(ctx, oldest);

			if (err)
				return err;
		}
	}
}

/* Submit buf asynchronously via O_DIRECT write_iter. Keeps up to
 * ctx->max_inflight disjoint-offset write_iters in flight on ctx->target
 * so SATA NCQ stays fed while overlapping DMA with XOR + TCP splice.
 */
static int submit_flush(struct xor_dio_ctx *ctx, struct xd_buf *buf,
			u32 write_len, bool sync_wait)
{
	struct iov_iter iter;
	u32 nr;
	ssize_t ret;
	int err;

	if (!write_len)
		return 0;
	if (!ctx->target)
		return -EBADF;
	if (write_len > ctx->staging_size || (write_len & (XD_ALIGN - 1)))
		return -EINVAL;

	err = wait_inflight_limit(ctx);
	if (err)
		return err;

	nr = write_len >> PAGE_SHIFT;
	iov_iter_bvec(&iter, ITER_SOURCE, buf->bvecs, nr, write_len);

	init_sync_kiocb(&buf->iocb, ctx->target);
	buf->iocb.ki_pos = ctx->file_pos;
	buf->iocb.ki_flags |= IOCB_DIRECT;
	buf->iocb.ki_complete = xor_dio_io_complete;
	buf->io_expected = write_len;
	buf->io_res = 0;
	buf->submit_seq = ++ctx->next_submit_seq;
	reinit_completion(&buf->io_done);
	buf->io_inflight = true;

	kiocb_start_write(&buf->iocb);
	ret = ctx->target->f_op->write_iter(&buf->iocb, &iter);
	if (ret != -EIOCBQUEUED) {
		kiocb_end_write(&buf->iocb);
		buf->io_inflight = false;
		buf->io_res = ret;
		if (ret != (ssize_t)write_len) {
			ctx->poisoned = true;
			return ret < 0 ? (int)ret : -EIO;
		}
	}

	ctx->file_pos += write_len;

	if (sync_wait)
		return wait_buf_io(ctx, buf);
	return 0;
}

static void release_segs(struct xor_dio_ctx *ctx)
{
	u32 i;

	for (i = 0; i < ctx->nsegs; i++)
		put_page(ctx->segs[i].page);
	ctx->nsegs = 0;
	ctx->batch_bytes = 0;
}

static void release_source_dma(struct xor_dio_ctx *ctx, struct device *dev)
{
	u32 i;

	for (i = 0; i < ctx->nchunks; i++) {
		struct xd_chunk *ch = &ctx->chunks[i];

		if (ch->mapped) {
			dma_unmap_page(dev, ch->src_dma, ch->len,
				       DMA_TO_DEVICE);
			ch->mapped = false;
		}
	}
	ctx->nchunks = 0;
}

static void staging_zero(struct xd_buf *buf, u32 from, u32 to)
{
	memset((char *)buf->vaddr + from, 0, to - from);
}

static void run_tiny_copies(struct xor_dio_ctx *ctx, struct xd_buf *buf)
{
	u32 i;

	for (i = 0; i < ctx->ntinies; i++) {
		struct xd_tiny *t = &ctx->tinies[i];

		memcpy((char *)buf->vaddr + t->dst_off,
		       page_address(t->src_head) + t->src_off, t->len);
	}
}

/* Split pipe segments into one XOR descriptor per segment. The CMA staging
 * buffer is physically contiguous, and a segment always lies inside one
 * (possibly compound) source page, so no page-size splitting is needed.
 */
static int build_batch(struct xor_dio_ctx *ctx)
{
	u32 i;

	for (i = 0; i < ctx->nsegs; i++) {
		struct xd_seg *s = &ctx->segs[i];
		struct page *head = compound_head(s->page);
		u32 head_size = PageHead(head) ?
			PAGE_SIZE << compound_order(head) : PAGE_SIZE;
		u64 abs_off = ((u64)(page_to_pfn(s->page) -
				     page_to_pfn(head)) << PAGE_SHIFT) + s->off;

		if (abs_off + s->len > head_size)
			return -EINVAL;
		if (s->len < 128) {
			struct xd_tiny *t;

			if (ctx->ntinies >= XD_MAX_TINIES)
				return -E2BIG;
			t = &ctx->tinies[ctx->ntinies++];
			t->src_head = head;
			t->src_off = abs_off;
			t->dst_off = s->dst_off;
			t->len = s->len;
		} else {
			struct xd_chunk *ch;

			if (ctx->nchunks >= XD_MAX_CHUNKS)
				return -E2BIG;
			ch = &ctx->chunks[ctx->nchunks++];
			ch->src_head = head;
			ch->src_off = (u32)abs_off;
			ch->len = s->len;
			ch->dst_off = s->dst_off;
			ch->src_dma = DMA_MAPPING_ERROR;
			ch->mapped = false;
		}
	}
	return 0;
}

/* Map only the exact owned byte range [src_off .. src_off + len] of each
 * chunk so we never overlap unowned RX fragments inside shared 32 KiB
 * page_pool compound pages. Runs outside xor_locks[] so cache cleaning under
 * trust_pp_pages=0 does not stall the XOR channel for other threads.
 *
 * When trust_pp_pages=1, page_pool RX pages reuse their existing flat 1:1
 * direct-DMA address without cache cleaning (Kirkwood has no IOMMU, and
 * holding a page ref keeps the physical backing valid).
 */
static int map_source_pages(struct xor_dio_ctx *ctx, struct device *dev)
{
	u32 i;

	for (i = 0; i < ctx->nchunks; i++) {
		struct xd_chunk *ch = &ctx->chunks[i];
		dma_addr_t dma;

		if (trust_pp_pages && page_pool_page_is_pp(ch->src_head)) {
			dma = page_pool_get_dma_addr(ch->src_head);
			if (dma && !dma_mapping_error(dev, dma)) {
				ch->src_dma = dma + ch->src_off;
				ch->mapped = false;
				continue;
			}
			/* Fall back safely to explicit DMA mapping. */
		}

		{
			u32 page_idx = ch->src_off >> PAGE_SHIFT;
			u32 page_off = ch->src_off & ~PAGE_MASK;
			struct page *sub = pfn_to_page(page_to_pfn(ch->src_head) +
						       page_idx);

			dma = dma_map_page(dev, sub, page_off, ch->len,
					   DMA_TO_DEVICE);
			if (dma_mapping_error(dev, dma))
				return -ENOMEM;
			ch->src_dma = dma;
			ch->mapped = true;
		}
	}
	return 0;
}

static int process_batch(struct xor_dio_ctx *ctx, u32 bytes)
{
	struct xd_buf *buf = &ctx->bufs[ctx->cur_buf];
	int chan_idx = 0;
	struct device *dev = NULL;
	dma_cookie_t cookie = 0;
	u32 i;
	int ret;

	if (!bytes || bytes != ctx->batch_bytes) {
		ret = -EINVAL;
		goto fail_no_dma;
	}

	ctx->nchunks = 0;
	ctx->ntinies = 0;
	ret = build_batch(ctx);
	if (ret)
		goto fail_no_dma;

	if (ctx->nchunks) {
		int attempt;

		/* Note: Kirkwood's two Orion XOR engines share a flat 1:1
		 * direct-DMA MBus address space, so the coherent staging DMA
		 * address allocated on xor_devs[0] is valid on xor_devs[1].
		 */
		if (xor_nchans > 1)
			chan_idx = atomic_inc_return(&xor_chan_rr) & 1;
		dev = xor_devs[chan_idx];

		ret = map_source_pages(ctx, dev);
		if (ret)
			goto fail_unmap;

		for (i = 0; i < ctx->nchunks; i++) {
			struct xd_chunk *ch = &ctx->chunks[i];

			ctx->ops[i].dst = buf->dma + ch->dst_off;
			ctx->ops[i].src = ch->src_dma;
			ctx->ops[i].len = ch->len;
		}

		ret = -EBUSY;
		for (attempt = 0; attempt < XD_EBUSY_RETRIES; attempt++) {
			mutex_lock(&xor_locks[chan_idx]);
			reinit_completion(&ctx->xor_done);
			ret = mv_xor_memcpy_batch(xor_chans[chan_idx], ctx->ops,
						  ctx->nchunks, xor_dio_cb,
						  ctx, &cookie);
			if (!ret)
				break;
			mutex_unlock(&xor_locks[chan_idx]);
			if (ret != -EBUSY)
				goto fail_unmap;
			usleep_range(50, 200);
		}
		if (ret)
			goto fail_unmap;

		if (!wait_for_completion_timeout(&ctx->xor_done,
						 msecs_to_jiffies(XD_XOR_TIMEOUT_MS))) {
			/* Hardware may still own pages/mappings. Never unmap
			 * or free them; poison this context permanently and
			 * pin the module so the callback remains valid.
			 */
			pr_err(XOR_DIO_NAME ": XOR completion timeout\n");
			ctx->poisoned = true;
			ctx->dma_poisoned = true;
			if (!ctx->module_ref_held) {
				if (try_module_get(THIS_MODULE))
					ctx->module_ref_held = true;
				else
					pr_err(XOR_DIO_NAME ": failed to pin module on poison\n");
			}
			mutex_unlock(&xor_locks[chan_idx]);
			return -ETIMEDOUT;
		}
		mutex_unlock(&xor_locks[chan_idx]);
		release_source_dma(ctx, dev);
	}

	run_tiny_copies(ctx, buf);
	ctx->ntinies = 0;
	release_segs(ctx);

	buf->filled += bytes;
	ctx->stream_len += bytes;
	if (buf->filled == ctx->staging_size) {
		ret = submit_flush(ctx, buf, ctx->staging_size, false);
		buf->filled = 0;
		if (ret)
			return ret;
		ctx->cur_buf = (ctx->cur_buf + 1) % ctx->num_bufs;
	}
	return 0;

fail_unmap:
	release_source_dma(ctx, dev);
fail_no_dma:
	ctx->poisoned = true;
	ctx->ntinies = 0;
	release_segs(ctx);
	return ret;
}

static void free_staging_bufs(struct xor_dio_ctx *ctx)
{
	u32 b;

	for (b = 0; b < ctx->num_bufs; b++) {
		struct xd_buf *buf = &ctx->bufs[b];

		kfree(buf->bvecs);
		buf->bvecs = NULL;
		if (buf->vaddr) {
			dma_free_coherent(xor_devs[0], ctx->staging_size,
					  buf->vaddr, buf->dma);
			buf->vaddr = NULL;
		}
	}
}

static int xor_dio_open(struct inode *inode, struct file *file)
{
	struct xor_dio_ctx *ctx;
	u64 requested;
	u32 pages, p, b;

	ctx = kzalloc(sizeof(*ctx), GFP_KERNEL);
	if (!ctx)
		return -ENOMEM;
	mutex_init(&ctx->lock);
	init_completion(&ctx->xor_done);

	ctx->max_inflight = clamp_t(u32, max_inflight, 1, XD_MAX_BUFS - 1);
	ctx->num_bufs = ctx->max_inflight + 1;

	requested = (u64)staging_kb * 1024;
	pages = DIV_ROUND_UP(requested, PAGE_SIZE);
	pages = clamp_t(u32, pages, XD_MIN_STAGING_PAGES, XD_MAX_STAGING_PAGES);
	ctx->staging_pages_nr = pages;
	ctx->staging_size = pages * PAGE_SIZE;

	for (b = 0; b < ctx->num_bufs; b++) {
		struct xd_buf *buf = &ctx->bufs[b];

		init_completion(&buf->io_done);
		buf->vaddr = dma_alloc_coherent(xor_devs[0], ctx->staging_size,
						&buf->dma, GFP_KERNEL);
		if (!buf->vaddr) {
			pr_err(XOR_DIO_NAME ": dma_alloc_coherent(%u KiB) failed\n",
			       ctx->staging_size >> 10);
			goto fail;
		}
		if (is_vmalloc_addr(buf->vaddr)) {
			pr_err(XOR_DIO_NAME ": coherent staging is not linear; require CMA + !HIGHMEM\n");
			free_staging_bufs(ctx);
			kfree(ctx);
			return -EOPNOTSUPP;
		}
		buf->page0 = virt_to_page(buf->vaddr);
		buf->bvecs = kcalloc(pages, sizeof(*buf->bvecs), GFP_KERNEL);
		if (!buf->bvecs)
			goto fail;
		for (p = 0; p < pages; p++) {
			struct page *page = pfn_to_page(page_to_pfn(buf->page0) + p);

			bvec_set_page(&buf->bvecs[p], page, PAGE_SIZE, 0);
		}
	}

	ctx->segs = kcalloc(XD_MAX_SEGS, sizeof(*ctx->segs), GFP_KERNEL);
	ctx->chunks = kcalloc(XD_MAX_CHUNKS, sizeof(*ctx->chunks), GFP_KERNEL);
	ctx->tinies = kcalloc(XD_MAX_TINIES, sizeof(*ctx->tinies), GFP_KERNEL);
	ctx->ops = kcalloc(XD_MAX_CHUNKS, sizeof(*ctx->ops), GFP_KERNEL);
	if (!ctx->segs || !ctx->chunks || !ctx->tinies || !ctx->ops)
		goto fail;
	file->private_data = ctx;
	return 0;

fail:
	kfree(ctx->segs);
	kfree(ctx->chunks);
	kfree(ctx->tinies);
	kfree(ctx->ops);
	free_staging_bufs(ctx);
	kfree(ctx);
	return -ENOMEM;
}

static int xor_dio_release(struct inode *inode, struct file *file)
{
	struct xor_dio_ctx *ctx = file->private_data;
	struct file *target;

	if (!ctx)
		return 0;
	mutex_lock(&ctx->lock);
	wait_all_io(ctx);
	target = ctx->target;
	ctx->target = NULL;
	if (ctx->dma_poisoned) {
		/* Keep ctx, staging buffers, mappings and page refs alive until
		 * the hardware callback has run. Module ref is held.
		 */
		mutex_unlock(&ctx->lock);
		if (target)
			fput(target);
		return 0;
	}
	mutex_unlock(&ctx->lock);
	if (target)
		fput(target);
	kfree(ctx->segs);
	kfree(ctx->chunks);
	kfree(ctx->tinies);
	kfree(ctx->ops);
	free_staging_bufs(ctx);
	kfree(ctx);
	return 0;
}

static long xor_dio_ioctl(struct file *file, unsigned int cmd, unsigned long arg)
{
	struct xor_dio_ctx *ctx = file->private_data;
	int ret = 0;

	if (!ctx)
		return -EBADF;

	switch (cmd) {
	case XOR_DIO_SET_TARGET: {
		struct file *target, *old = NULL;
		s32 fd;

		if (copy_from_user(&fd, (void __user *)arg, sizeof(fd)))
			return -EFAULT;
		if (fd < 0)
			return -EBADF;
		target = fget(fd);
		if (!target)
			return -EBADF;
		if (!(target->f_mode & FMODE_WRITE) ||
		    !(target->f_flags & O_DIRECT) ||
		    (target->f_flags & O_APPEND) ||
		    !S_ISREG(target->f_inode->i_mode) ||
		    !target->f_op->write_iter ||
		    target->f_op == file->f_op) {
			fput(target);
			return -EINVAL;
		}
		mutex_lock(&ctx->lock);
		if (ctx->dma_poisoned) {
			mutex_unlock(&ctx->lock);
			fput(target);
			return -EIO;
		}
		wait_all_io(ctx);
		old = ctx->target;
		ctx->target = target;
		ctx->file_pos = 0;
		ctx->stream_len = 0;
		ctx->cur_buf = 0;
		{
			u32 b;
			for (b = 0; b < ctx->num_bufs; b++)
				ctx->bufs[b].filled = 0;
		}
		ctx->poisoned = false;
		mutex_unlock(&ctx->lock);
		if (old)
			fput(old);
		break;
	}
	case XOR_DIO_FINISH: {
		struct xd_buf *buf;
		u32 padded;
		int err;

		mutex_lock(&ctx->lock);
		if (!ctx->target) {
			mutex_unlock(&ctx->lock);
			return -EBADF;
		}
		err = wait_all_io(ctx);
		if (ctx->poisoned) {
			mutex_unlock(&ctx->lock);
			return err ? err : -EIO;
		}
		if (err) {
			mutex_unlock(&ctx->lock);
			return err;
		}
		buf = &ctx->bufs[ctx->cur_buf];
		if (buf->filled) {
			padded = round_up(buf->filled, XD_ALIGN);
			if (padded > ctx->staging_size) {
				mutex_unlock(&ctx->lock);
				return -EINVAL;
			}
			staging_zero(buf, buf->filled, padded);
			err = submit_flush(ctx, buf, padded, true);
			buf->filled = 0;
			if (err) {
				mutex_unlock(&ctx->lock);
				return err;
			}
		}
		mutex_unlock(&ctx->lock);
		break;
	}
	case XOR_DIO_RESET: {
		struct file *old;
		bool dma_bad;

		mutex_lock(&ctx->lock);
		wait_all_io(ctx);
		old = ctx->target;
		ctx->target = NULL;
		dma_bad = ctx->dma_poisoned;
		if (!dma_bad) {
			u32 b;
			ctx->file_pos = 0;
			ctx->stream_len = 0;
			ctx->cur_buf = 0;
			for (b = 0; b < ctx->num_bufs; b++)
				ctx->bufs[b].filled = 0;
			ctx->poisoned = false;
			ctx->ntinies = 0;
		}
		mutex_unlock(&ctx->lock);
		if (old)
			fput(old);
		if (dma_bad)
			return -EIO;
		break;
	}
	default:
		ret = -ENOTTY;
	}
	return ret;
}

static int xor_dio_actor(struct pipe_inode_info *pipe, struct pipe_buffer *buf,
			 struct splice_desc *sd)
{
	struct xor_dio_ctx *ctx = sd->u.data;
	struct xd_buf *cur;
	u32 space, take;
	struct xd_seg *seg;

	if (!ctx || !ctx->target)
		return -EBADF;
	if (ctx->nsegs >= XD_MAX_SEGS)
		return 0;
	cur = &ctx->bufs[ctx->cur_buf];
	space = ctx->staging_size - cur->filled - ctx->batch_bytes;
	if (!space)
		return 0;
	take = min_t(u32, sd->len, space);
	if (!take)
		return 0;
	if (!try_get_page(buf->page))
		return -EFAULT;
	seg = &ctx->segs[ctx->nsegs++];
	seg->page = buf->page;
	seg->off = buf->offset;
	seg->len = take;
	seg->dst_off = cur->filled + ctx->batch_bytes;
	ctx->batch_bytes += take;
	return take;
}

static ssize_t xor_dio_splice_write(struct pipe_inode_info *pipe,
				    struct file *out, loff_t *ppos,
				    size_t len, unsigned int flags)
{
	struct xor_dio_ctx *ctx = out->private_data;
	struct xd_buf *cur;
	struct splice_desc sd;
	size_t want;
	ssize_t ret;

	if (!ctx)
		return -EBADF;
	mutex_lock(&ctx->lock);
	if (!ctx->target) {
		mutex_unlock(&ctx->lock);
		return -EBADF;
	}
	if (ctx->poisoned) {
		mutex_unlock(&ctx->lock);
		return -EIO;
	}
	cur = &ctx->bufs[ctx->cur_buf];
	if (cur->filled == ctx->staging_size) {
		int err = submit_flush(ctx, cur, ctx->staging_size, false);

		cur->filled = 0;
		if (err) {
			mutex_unlock(&ctx->lock);
			return err;
		}
		ctx->cur_buf = (ctx->cur_buf + 1) % ctx->num_bufs;
		cur = &ctx->bufs[ctx->cur_buf];
	}
	/* Ensure the active buffer is not still in flight before writing into it. */
	if (cur->io_inflight) {
		int err = wait_buf_io(ctx, cur);

		if (err) {
			mutex_unlock(&ctx->lock);
			return err;
		}
	}
	want = min_t(size_t, len, ctx->staging_size - cur->filled);
	if (!want) {
		mutex_unlock(&ctx->lock);
		return 0;
	}

	ctx->nsegs = 0;
	ctx->batch_bytes = 0;
	memset(&sd, 0, sizeof(sd));
	sd.total_len = want;
	sd.flags = flags | SPLICE_F_NONBLOCK;
	sd.u.data = ctx;

	pipe_lock(pipe);
	ret = __splice_from_pipe(pipe, &sd, xor_dio_actor);
	pipe_unlock(pipe);

	if (ret <= 0) {
		if (ctx->nsegs)
			release_segs(ctx);
		mutex_unlock(&ctx->lock);
		return ret;
	}
	if (!ctx->nsegs || ctx->batch_bytes != (u32)ret) {
		release_segs(ctx);
		ctx->poisoned = true;
		mutex_unlock(&ctx->lock);
		return -EIO;
	}
	{
		int err = process_batch(ctx, ret);

		mutex_unlock(&ctx->lock);
		return err ? err : ret;
	}
}

static ssize_t xor_dio_write_iter(struct kiocb *iocb, struct iov_iter *from)
{
	struct xor_dio_ctx *ctx = iocb->ki_filp->private_data;
	size_t done = 0;

	if (!ctx)
		return -EBADF;
	mutex_lock(&ctx->lock);
	if (!ctx->target) {
		mutex_unlock(&ctx->lock);
		return -EBADF;
	}
	if (ctx->poisoned) {
		mutex_unlock(&ctx->lock);
		return -EIO;
	}
	while (iov_iter_count(from)) {
		struct xd_buf *cur = &ctx->bufs[ctx->cur_buf];
		u32 space;
		u32 chunk;
		size_t copied;

		if (cur->io_inflight) {
			int err = wait_buf_io(ctx, cur);

			if (err) {
				mutex_unlock(&ctx->lock);
				return err;
			}
		}
		space = ctx->staging_size - cur->filled;
		if (!space) {
			int err = submit_flush(ctx, cur, ctx->staging_size, false);

			cur->filled = 0;
			if (err) {
				mutex_unlock(&ctx->lock);
				return err;
			}
			ctx->cur_buf = (ctx->cur_buf + 1) % ctx->num_bufs;
			cur = &ctx->bufs[ctx->cur_buf];
			if (cur->io_inflight) {
				err = wait_buf_io(ctx, cur);
				if (err) {
					mutex_unlock(&ctx->lock);
					return err;
				}
			}
			space = ctx->staging_size;
		}
		chunk = min_t(size_t, space, iov_iter_count(from));
		copied = copy_from_iter((char *)cur->vaddr + cur->filled,
					chunk, from);
		if (!copied) {
			ctx->poisoned = true;
			mutex_unlock(&ctx->lock);
			return -EFAULT;
		}
		cur->filled += copied;
		ctx->stream_len += copied;
		done += copied;
		if (cur->filled == ctx->staging_size) {
			int err = submit_flush(ctx, cur, ctx->staging_size, false);

			cur->filled = 0;
			if (err) {
				mutex_unlock(&ctx->lock);
				return err;
			}
			ctx->cur_buf = (ctx->cur_buf + 1) % ctx->num_bufs;
		}
	}
	mutex_unlock(&ctx->lock);
	return done;
}

static const struct file_operations xor_dio_fops = {
	.owner = THIS_MODULE,
	.open = xor_dio_open,
	.release = xor_dio_release,
	.unlocked_ioctl = xor_dio_ioctl,
	.splice_write = xor_dio_splice_write,
	.write_iter = xor_dio_write_iter,
	.llseek = noop_llseek,
};

static struct miscdevice xor_dio_miscdev = {
	.minor = MISC_DYNAMIC_MINOR,
	.name = XOR_DIO_NAME,
	.fops = &xor_dio_fops,
	.mode = 0600,
};

static int __init xor_dio_init(void)
{
	dma_cap_mask_t mask;
	int i, ret;

	dma_cap_zero(mask);
	dma_cap_set(DMA_MEMCPY, mask);
	mutex_init(&xor_locks[0]);
	mutex_init(&xor_locks[1]);
	for (i = 0; i < 2; i++) {
		struct dma_chan *chan = dma_request_chan_by_mask(&mask);

		if (IS_ERR(chan))
			break;
		xor_chans[i] = chan;
		xor_devs[i] = chan->device->dev;
		xor_nchans++;
	}
	if (!xor_nchans) {
		pr_err(XOR_DIO_NAME ": no DMA_MEMCPY channel\n");
		return -ENODEV;
	}
	pr_info(XOR_DIO_NAME ": %d channel(s), using %s, staging_kb=%u, max_inflight=%u, trust_pp=%d\n",
		xor_nchans, dma_chan_name(xor_chans[0]), staging_kb,
		clamp_t(u32, max_inflight, 1, XD_MAX_BUFS - 1), trust_pp_pages);

	ret = misc_register(&xor_dio_miscdev);
	if (ret) {
		for (i = 0; i < xor_nchans; i++)
			dma_release_channel(xor_chans[i]);
		return ret;
	}
	return 0;
}

static void __exit xor_dio_exit(void)
{
	int i;

	misc_deregister(&xor_dio_miscdev);
	for (i = 0; i < xor_nchans; i++) {
		if (xor_chans[i])
			dma_release_channel(xor_chans[i]);
	}
}

module_init(xor_dio_init);
module_exit(xor_dio_exit);
MODULE_LICENSE("GPL");
MODULE_DESCRIPTION("Kirkwood XOR DMA splice-to-O_DIRECT sink");
