// SPDX-License-Identifier: GPL-2.0
/*
 * xor_dio - splice sink that gathers pipe/skb pages into aligned staging pages
 * with the Kirkwood/Orion XOR DMA engine, then submits them to an O_DIRECT file.
 *
 * Userspace flow:
 *   open("/dev/xor_dio")
 *   ioctl(fd, XOR_DIO_SET_TARGET, &target_fd)   // O_DIRECT file, offset 0
 *   splice(socket -> pipe)                       // zero copy
 *   splice(pipe -> xor_dio_fd)                   // XOR copies into staging
 *   ioctl(fd, XOR_DIO_FINISH)                    // flush final padded block
 *   ftruncate(target_fd, content_length)         // trim tail padding
 *   ioctl(fd, XOR_DIO_RESET)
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
#include <linux/bio.h>
#include <linux/gfp.h>
#include <linux/mm.h>
#include <linux/file.h>
#include <linux/mutex.h>
#include <linux/completion.h>
#include <linux/slab.h>
#include <linux/ioctl.h>
#include <linux/string.h>

#define XOR_DIO_NAME "xor_dio"

#define XOR_DIO_IOC_MAGIC 'X'
#define XOR_DIO_SET_TARGET _IOW(XOR_DIO_IOC_MAGIC, 1, __s32)
#define XOR_DIO_FINISH _IO(XOR_DIO_IOC_MAGIC, 2)
#define XOR_DIO_RESET _IO(XOR_DIO_IOC_MAGIC, 3)

#define XD_ALIGN PAGE_SIZE
#define XD_MAX_SEGS 1024
#define XD_MAX_CHUNKS 2048
#define XD_MAX_TINIES 2048
#define XD_MAX_SRC_MAPS 1024
#define XD_MAX_STAGING_PAGES 256
#define XD_MIN_STAGING_PAGES 16
#define XD_XOR_TIMEOUT_MS 3000

static unsigned int staging_kb = 512;
module_param(staging_kb, uint, 0444);
MODULE_PARM_DESC(staging_kb, "per-open staging buffer size in KiB (default 512)");

struct xd_seg {
	struct page *page;
	u32 off;		/* offset relative to page (may be inside compound) */
	u32 len;
	u32 dst_off;		/* absolute offset in staging buffer */
};

struct xd_chunk {
	struct page *src_page;	/* source subpage for this chunk */
	u32 src_off;		/* offset inside src_page */
	u32 len;
	u32 dst_off;		/* absolute staging offset */
	dma_addr_t src_dma;
	dma_addr_t dst_dma;
};

struct xd_tiny {
	struct page *src_page;
	u32 src_off;
	u32 dst_off;
	u32 len;
};

struct xd_src_map {
	struct page *head;
	dma_addr_t dma;
	u32 size;
	u64 phys_base;
};

struct xor_dio_ctx {
	struct mutex lock;
	struct file *target;
	loff_t file_pos;
	u64 stream_len;

	struct page **staging_pages;
	u32 staging_pages_nr;
	u32 staging_size;
	u32 filled;

	struct xd_seg *segs;
	u32 nsegs;
	u32 batch_bytes;

	struct xd_chunk *chunks;
	u32 nchunks;
	struct xd_tiny *tinies;
	u32 ntinies;
	struct xd_src_map *src_maps;
	u32 nsrc_maps;
	struct bio_vec *bvecs;
	struct dma_async_tx_descriptor **txs;

	dma_addr_t *dst_dma;
	int dst_first;
	int dst_last;

	struct completion xor_done;
};

static struct dma_chan *xor_chan;
static DEFINE_MUTEX(xor_chan_lock);
static struct device *xor_dev;

static void xor_dio_cb(void *param)
{
	struct xor_dio_ctx *ctx = param;

	complete(&ctx->xor_done);
}

static void release_segs(struct xor_dio_ctx *ctx)
{
	u32 i;

	for (i = 0; i < ctx->nsegs; i++)
		put_page(ctx->segs[i].page);
	ctx->nsegs = 0;
	ctx->batch_bytes = 0;
}

static void release_staging_dma(struct xor_dio_ctx *ctx)
{
	int i;

	if (!ctx->dst_dma || ctx->dst_first < 0 ||
	    ctx->dst_last < ctx->dst_first)
		return;
	for (i = ctx->dst_first; i <= ctx->dst_last; i++) {
		if (ctx->dst_dma[i] != DMA_MAPPING_ERROR) {
			dma_unmap_page(xor_dev, ctx->dst_dma[i], PAGE_SIZE,
				       DMA_BIDIRECTIONAL);
			ctx->dst_dma[i] = DMA_MAPPING_ERROR;
		}
	}
	ctx->dst_first = -1;
	ctx->dst_last = -1;
}

static void release_source_dma(struct xor_dio_ctx *ctx)
{
	u32 i;

	for (i = 0; i < ctx->nsrc_maps; i++) {
		dma_unmap_page(xor_dev, ctx->src_maps[i].dma,
			       ctx->src_maps[i].size, DMA_TO_DEVICE);
		ctx->src_maps[i].head = NULL;
	}
	ctx->nsrc_maps = 0;
	ctx->nchunks = 0;
}

static int map_source_chunk(struct xor_dio_ctx *ctx, struct xd_chunk *ch)
{
	struct page *head = compound_head(ch->src_page);
	u64 phys;
	u32 i;

	for (i = 0; i < ctx->nsrc_maps; i++) {
		if (ctx->src_maps[i].head == head)
			goto found;
	}
	if (ctx->nsrc_maps >= XD_MAX_SRC_MAPS)
		return -E2BIG;
	{
		struct xd_src_map *m = &ctx->src_maps[ctx->nsrc_maps];
		u32 size = 1U << PAGE_SHIFT;
		dma_addr_t dma;

		if (PageHead(head))
			size = PAGE_SIZE << compound_order(head);
		dma = dma_map_page(xor_dev, head, 0, size, DMA_TO_DEVICE);
		if (dma_mapping_error(xor_dev, dma))
			return -ENOMEM;
		m->head = head;
		m->dma = dma;
		m->size = size;
		m->phys_base = page_to_phys(head);
		ctx->nsrc_maps++;
	}
found:
	phys = page_to_phys(ch->src_page) + ch->src_off;
	if (phys < ctx->src_maps[i].phys_base ||
	    phys >= ctx->src_maps[i].phys_base + ctx->src_maps[i].size)
		return -EINVAL;
	ch->src_dma = ctx->src_maps[i].dma +
		      (dma_addr_t)(phys - ctx->src_maps[i].phys_base);
	return 0;
}

static int flush_pages(struct xor_dio_ctx *ctx, u32 write_len)
{
	struct iov_iter iter;
	u32 done = 0;
	u32 off = 0;
	u32 nr = 0;

	if (!write_len)
		return 0;
	if (!ctx->target)
		return -EBADF;
	if (write_len > ctx->staging_size || (write_len & (XD_ALIGN - 1)))
		return -EINVAL;

	while (off < write_len) {
		u32 len = min_t(u32, PAGE_SIZE, write_len - off);

		bvec_set_page(&ctx->bvecs[nr], ctx->staging_pages[nr], len, 0);
		nr++;
		off += len;
	}

	iov_iter_bvec(&iter, ITER_SOURCE, ctx->bvecs, nr, write_len);
	while (iov_iter_count(&iter)) {
		ssize_t ret = vfs_iter_write(ctx->target, &iter,
					     &ctx->file_pos, 0);
		if (ret < 0)
			return ret;
		if (ret == 0)
			return -EIO;
		done += ret;
	}
	return done == write_len ? 0 : -EIO;
}

static void staging_zero(struct xor_dio_ctx *ctx, u32 from, u32 to)
{
	while (from < to) {
		u32 page_idx = from >> PAGE_SHIFT;
		u32 page_off = from & ~PAGE_MASK;
		u32 len = min_t(u32, PAGE_SIZE - page_off, to - from);

		memset(page_address(ctx->staging_pages[page_idx]) + page_off,
		       0, len);
		from += len;
	}
}

static void run_tiny_copies(struct xor_dio_ctx *ctx)
{
	u32 i;

	for (i = 0; i < ctx->ntinies; i++) {
		struct xd_tiny *t = &ctx->tinies[i];
		u32 dst_page = t->dst_off >> PAGE_SHIFT;
		u32 dst_off = t->dst_off & ~PAGE_MASK;

		memcpy(page_address(ctx->staging_pages[dst_page]) + dst_off,
		       page_address(t->src_page) + t->src_off, t->len);
	}
}

static int split_and_map_batch(struct xor_dio_ctx *ctx)
{
	struct xor_dio_ctx *c = ctx;
	u32 si, src_off, dst_off, rem, first_page, last_page;
	int i;

	/* Build chunk/tiny lists from the captured pipe segments. */
	for (si = 0; si < c->nsegs; si++) {
		struct xd_seg *s = &c->segs[si];

		src_off = s->off;
		dst_off = s->dst_off;
		rem = s->len;

		while (rem) {
			u32 src_page_idx = src_off >> PAGE_SHIFT;
			u32 src_in = src_off & ~PAGE_MASK;
			u32 dst_in = dst_off & ~PAGE_MASK;
			u32 chunk = min_t(u32, rem, PAGE_SIZE - src_in);
			struct page *src_page;

			chunk = min_t(u32, chunk, PAGE_SIZE - dst_in);
			if (!chunk)
				return -EINVAL;

			src_page = pfn_to_page(page_to_pfn(s->page) + src_page_idx);

			if (chunk < 128) {
				struct xd_tiny *t;

				if (c->ntinies >= XD_MAX_TINIES)
					return -E2BIG;
				t = &c->tinies[c->ntinies++];
				t->src_page = src_page;
				t->src_off = src_in;
				t->dst_off = dst_off;
				t->len = chunk;
			} else {
				struct xd_chunk *ch;

				if (c->nchunks >= XD_MAX_CHUNKS)
					return -E2BIG;
				ch = &c->chunks[c->nchunks++];
				ch->src_page = src_page;
				ch->src_off = src_in;
				ch->len = chunk;
				ch->dst_off = dst_off;
				ch->src_dma = DMA_MAPPING_ERROR;
				ch->dst_dma = DMA_MAPPING_ERROR;
			}
			src_off += chunk;
			dst_off += chunk;
			rem -= chunk;
		}
	}

	if (!c->nchunks)
		return 0;

	/* Map destination staging pages for XOR writes. Use BIDIRECTIONAL so
	 * dirty lines from any previous tiny CPU copy are preserved (cleaned)
	 * before DMA writes into the same page, then invalidated at unmap.
	 */
	first_page = c->filled >> PAGE_SHIFT;
	last_page = (c->filled + c->batch_bytes - 1) >> PAGE_SHIFT;
	if (last_page >= c->staging_pages_nr)
		return -EINVAL;
	c->dst_first = (int)first_page;
	c->dst_last = (int)last_page;

	for (i = c->dst_first; i <= c->dst_last; i++) {
		dma_addr_t dma;

		dma = dma_map_page(xor_dev, c->staging_pages[i], 0, PAGE_SIZE,
				   DMA_BIDIRECTIONAL);
		if (dma_mapping_error(xor_dev, dma))
			return -ENOMEM;
		c->dst_dma[i] = dma;
	}

	c->nsrc_maps = 0;
	for (i = 0; i < (int)c->nchunks; i++) {
		struct xd_chunk *ch = &c->chunks[i];
		u32 dst_page = ch->dst_off >> PAGE_SHIFT;
		u32 dst_in = ch->dst_off & ~PAGE_MASK;
		int err;

		err = map_source_chunk(c, ch);
		if (err)
			return err;
		ch->dst_dma = c->dst_dma[dst_page] + dst_in;
	}
	return 0;
}

static int submit_xor_batch(struct xor_dio_ctx *ctx)
{
	dma_cookie_t cookie = 0;
	u32 i;
	int ret = 0;
	enum dma_status st;

	if (!ctx->nchunks)
		return 0;

	mutex_lock(&xor_chan_lock);
	reinit_completion(&ctx->xor_done);

	for (i = 0; i < ctx->nchunks; i++) {
		unsigned long flags = DMA_CTRL_ACK;

		if (i == ctx->nchunks - 1)
			flags |= DMA_PREP_INTERRUPT;
		ctx->txs[i] = dmaengine_prep_dma_memcpy(xor_chan,
						       ctx->chunks[i].dst_dma,
						       ctx->chunks[i].src_dma,
						       ctx->chunks[i].len,
						       flags);
		if (!ctx->txs[i]) {
			ret = -ENOMEM;
			goto out;
		}
		/* Driver descriptor slots are reused without clearing callbacks;
		 * clear every descriptor or a stale callback/ctx pointer from an
		 * older transaction will be invoked during cleanup.
		 */
		ctx->txs[i]->callback = NULL;
		ctx->txs[i]->callback_result = NULL;
		ctx->txs[i]->callback_param = NULL;
	}
	/* Set the callback before submitting: mv_xor can start the channel as
	 * soon as the first descriptor is submitted.
	 */
	ctx->txs[ctx->nchunks - 1]->callback = xor_dio_cb;
	ctx->txs[ctx->nchunks - 1]->callback_param = ctx;
	for (i = 0; i < ctx->nchunks; i++) {
		cookie = dmaengine_submit(ctx->txs[i]);
		if (dma_submit_error(cookie)) {
			ret = -EIO;
			goto out;
		}
	}
	dma_async_issue_pending(xor_chan);

	if (!wait_for_completion_timeout(&ctx->xor_done,
					 msecs_to_jiffies(XD_XOR_TIMEOUT_MS))) {
		pr_err(XOR_DIO_NAME ": XOR completion timeout\n");
		ret = -ETIMEDOUT;
		goto out;
	}
	st = dmaengine_tx_status(xor_chan, cookie, NULL);
	if (st == DMA_ERROR) {
		pr_err(XOR_DIO_NAME ": XOR status error\n");
		ret = -EIO;
	}
out:
	mutex_unlock(&xor_chan_lock);
	return ret;
}

static int process_batch(struct xor_dio_ctx *ctx, u32 bytes)
{
	int ret;

	if (!bytes || bytes != ctx->batch_bytes)
		return -EINVAL;

	ret = split_and_map_batch(ctx);
	if (ret)
		goto err;

	ret = submit_xor_batch(ctx);
	if (ret)
		goto err;

	/* Device is done writing staging pages: unmap invalidates CPU alias. */
	release_staging_dma(ctx);
	release_source_dma(ctx);

	/* Small (<128 B) pieces are copied by CPU after DMA, before SATA map
	 * cleans the cache lines for the next direct write.
	 */
	run_tiny_copies(ctx);
	ctx->ntinies = 0;
	release_segs(ctx);

	ctx->filled += bytes;
	ctx->stream_len += bytes;

	if (ctx->filled == ctx->staging_size) {
		ret = flush_pages(ctx, ctx->staging_size);
		if (ret)
			return ret;
		ctx->filled = 0;
	}
	return 0;

err:
	release_staging_dma(ctx);
	release_source_dma(ctx);
	ctx->ntinies = 0;
	release_segs(ctx);
	return ret;
}

static int xor_dio_open(struct inode *inode, struct file *file)
{
	struct xor_dio_ctx *ctx;
	u32 pages, i;

	ctx = kzalloc(sizeof(*ctx), GFP_KERNEL);
	if (!ctx)
		return -ENOMEM;

	mutex_init(&ctx->lock);
	init_completion(&ctx->xor_done);
	ctx->dst_first = -1;
	ctx->dst_last = -1;

	pages = DIV_ROUND_UP(staging_kb * 1024, PAGE_SIZE);
	pages = clamp_t(u32, pages, XD_MIN_STAGING_PAGES, XD_MAX_STAGING_PAGES);
	ctx->staging_pages_nr = pages;
	ctx->staging_size = pages * PAGE_SIZE;

	ctx->staging_pages = kcalloc(pages, sizeof(*ctx->staging_pages), GFP_KERNEL);
	ctx->dst_dma = kcalloc(pages, sizeof(*ctx->dst_dma), GFP_KERNEL);
	ctx->segs = kcalloc(XD_MAX_SEGS, sizeof(*ctx->segs), GFP_KERNEL);
	ctx->chunks = kcalloc(XD_MAX_CHUNKS, sizeof(*ctx->chunks), GFP_KERNEL);
	ctx->tinies = kcalloc(XD_MAX_TINIES, sizeof(*ctx->tinies), GFP_KERNEL);
	ctx->src_maps = kcalloc(XD_MAX_SRC_MAPS, sizeof(*ctx->src_maps), GFP_KERNEL);
	ctx->bvecs = kcalloc(pages, sizeof(*ctx->bvecs), GFP_KERNEL);
	ctx->txs = kcalloc(XD_MAX_CHUNKS, sizeof(*ctx->txs), GFP_KERNEL);
	if (!ctx->staging_pages || !ctx->dst_dma || !ctx->segs || !ctx->chunks ||
	    !ctx->tinies || !ctx->src_maps || !ctx->bvecs || !ctx->txs) {
		kfree(ctx->staging_pages);
		kfree(ctx->dst_dma);
		kfree(ctx->segs);
		kfree(ctx->chunks);
		kfree(ctx->tinies);
		kfree(ctx->src_maps);
		kfree(ctx->bvecs);
		kfree(ctx->txs);
		kfree(ctx);
		return -ENOMEM;
	}
	for (i = 0; i < pages; i++) {
		ctx->dst_dma[i] = DMA_MAPPING_ERROR;
		ctx->staging_pages[i] = alloc_page(GFP_KERNEL | __GFP_ZERO);
		if (!ctx->staging_pages[i]) {
			while (i--)
				__free_page(ctx->staging_pages[i]);
			kfree(ctx->staging_pages);
			kfree(ctx->dst_dma);
			kfree(ctx->segs);
			kfree(ctx->chunks);
			kfree(ctx->tinies);
			kfree(ctx->src_maps);
			kfree(ctx->bvecs);
			kfree(ctx->txs);
			kfree(ctx);
			return -ENOMEM;
		}
	}
	file->private_data = ctx;
	return 0;
}

static int xor_dio_release(struct inode *inode, struct file *file)
{
	struct xor_dio_ctx *ctx = file->private_data;
	u32 i;

	if (!ctx)
		return 0;
	mutex_lock(&ctx->lock);
	if (ctx->target)
		fput(ctx->target);
	ctx->target = NULL;
	mutex_unlock(&ctx->lock);
	for (i = 0; i < ctx->staging_pages_nr; i++)
		if (ctx->staging_pages[i])
			__free_page(ctx->staging_pages[i]);
	kfree(ctx->staging_pages);
	kfree(ctx->dst_dma);
	kfree(ctx->segs);
	kfree(ctx->chunks);
	kfree(ctx->tinies);
	kfree(ctx->src_maps);
	kfree(ctx->bvecs);
	kfree(ctx->txs);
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
		struct file *target;
		s32 fd;

		if (copy_from_user(&fd, (void __user *)arg, sizeof(fd)))
			return -EFAULT;
		if (fd < 0)
			return -EBADF;
		target = fget(fd);
		if (!target)
			return -EBADF;
		if (!(target->f_mode & FMODE_WRITE) ||
		    !(target->f_flags & O_DIRECT)) {
			fput(target);
			return -EINVAL;
		}
		mutex_lock(&ctx->lock);
		if (ctx->target)
			fput(ctx->target);
		ctx->target = target;
		ctx->file_pos = 0;
		ctx->stream_len = 0;
		ctx->filled = 0;
		mutex_unlock(&ctx->lock);
		break;
	}
	case XOR_DIO_FINISH: {
		u32 padded;
		int ret2;

		mutex_lock(&ctx->lock);
		if (!ctx->target) {
			mutex_unlock(&ctx->lock);
			return -EBADF;
		}
		if (ctx->filled) {
			padded = round_up(ctx->filled, XD_ALIGN);
			/* on the final tail the staging buffer always has room
			 * for the alignment padding, because staging_size itself
			 * is page/aligned sized and filled < staging_size here.
			 */
			if (padded > ctx->staging_size) {
				mutex_unlock(&ctx->lock);
				return -EINVAL;
			}
			staging_zero(ctx, ctx->filled, padded);
			ret2 = flush_pages(ctx, padded);
			if (ret2) {
				mutex_unlock(&ctx->lock);
				return ret2;
			}
			ctx->filled = 0;
		}
		mutex_unlock(&ctx->lock);
		break;
	}
	case XOR_DIO_RESET:
		mutex_lock(&ctx->lock);
		if (ctx->target)
			fput(ctx->target);
		ctx->target = NULL;
		ctx->file_pos = 0;
		ctx->stream_len = 0;
		ctx->filled = 0;
		mutex_unlock(&ctx->lock);
		break;
	default:
		ret = -ENOTTY;
	}
	return ret;
}

static int xor_dio_actor(struct pipe_inode_info *pipe, struct pipe_buffer *buf,
			 struct splice_desc *sd)
{
	struct xor_dio_ctx *ctx = sd->u.data;
	u32 space, take;
	struct xd_seg *seg;

	if (!ctx || !ctx->target)
		return -EBADF;
	if (ctx->nsegs >= XD_MAX_SEGS)
		return 0;
	space = ctx->staging_size - ctx->filled - ctx->batch_bytes;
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
	seg->dst_off = ctx->filled + ctx->batch_bytes;
	ctx->batch_bytes += take;
	return take;
}

static ssize_t xor_dio_splice_write(struct pipe_inode_info *pipe,
				    struct file *out, loff_t *ppos,
				    size_t len, unsigned int flags)
{
	struct xor_dio_ctx *ctx = out->private_data;
	struct splice_desc sd;
	size_t want;
	ssize_t ret;
	int err;

	if (!ctx)
		return -EBADF;
	mutex_lock(&ctx->lock);
	if (!ctx->target) {
		mutex_unlock(&ctx->lock);
		return -EBADF;
	}
	if (ctx->filled == ctx->staging_size) {
		err = flush_pages(ctx, ctx->staging_size);
		if (err) {
			mutex_unlock(&ctx->lock);
			return err;
		}
		ctx->filled = 0;
	}
	want = min_t(size_t, len, ctx->staging_size - ctx->filled);
	if (!want) {
		mutex_unlock(&ctx->lock);
		return 0;
	}

	ctx->nsegs = 0;
	ctx->batch_bytes = 0;
	ctx->nchunks = 0;
	ctx->ntinies = 0;
	ctx->dst_first = -1;
	ctx->dst_last = -1;

	memset(&sd, 0, sizeof(sd));
	sd.total_len = want;
	sd.flags = flags;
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
		mutex_unlock(&ctx->lock);
		return -EIO;
	}
	err = process_batch(ctx, ret);
	if (err)
		ret = err;
	mutex_unlock(&ctx->lock);
	return ret;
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
	while (iov_iter_count(from)) {
		u32 space = ctx->staging_size - ctx->filled;
		u32 page_idx, page_off, chunk;
		char *dst;
		size_t copied;

		if (!space) {
			int err = flush_pages(ctx, ctx->staging_size);
			if (err) {
				mutex_unlock(&ctx->lock);
				return done ? done : err;
			}
			ctx->filled = 0;
			space = ctx->staging_size;
		}
		page_idx = ctx->filled >> PAGE_SHIFT;
		page_off = ctx->filled & ~PAGE_MASK;
		chunk = min_t(u32, space, PAGE_SIZE - page_off);
		chunk = min_t(u32, chunk, iov_iter_count(from));
		dst = page_address(ctx->staging_pages[page_idx]) + page_off;
		copied = copy_from_iter(dst, chunk, from);
		if (!copied) {
			mutex_unlock(&ctx->lock);
			return done ? done : -EFAULT;
		}
		ctx->filled += copied;
		ctx->stream_len += copied;
		done += copied;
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
	int ret;

	dma_cap_zero(mask);
	dma_cap_set(DMA_MEMCPY, mask);
	xor_chan = dma_request_chan_by_mask(&mask);
	if (IS_ERR(xor_chan)) {
		pr_err(XOR_DIO_NAME ": no DMA_MEMCPY channel: %ld\n",
		       PTR_ERR(xor_chan));
		return PTR_ERR(xor_chan);
	}
	xor_dev = xor_chan->device->dev;
	pr_info(XOR_DIO_NAME ": using %s (%s), staging_kb=%u\n",
		dma_chan_name(xor_chan), dev_name(xor_dev), staging_kb);

	ret = misc_register(&xor_dio_miscdev);
	if (ret) {
		dma_release_channel(xor_chan);
		xor_chan = NULL;
		return ret;
	}
	return 0;
}

static void __exit xor_dio_exit(void)
{
	misc_deregister(&xor_dio_miscdev);
	if (xor_chan) {
		dma_release_channel(xor_chan);
		xor_chan = NULL;
	}
}

module_init(xor_dio_init);
module_exit(xor_dio_exit);
MODULE_LICENSE("GPL");
MODULE_DESCRIPTION("Kirkwood XOR DMA splice-to-O_DIRECT bounce sink");
