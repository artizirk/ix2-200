// SPDX-License-Identifier: GPL-2.0
/*
 * xor_dio - splice sink that gathers pipe/skb pages into a CMA-backed,
 * physically contiguous staging buffer using the Kirkwood/Orion XOR DMA
 * engine, then submits it to an O_DIRECT file via vfs_iter_write().
 *
 * The staging buffer is allocated with dma_alloc_coherent() from CMA. With
 * CONFIG_CMA + CONFIG_DMA_CMA on ARMv5 this gives a physically contiguous,
 * uncached linear mapping; the CPU can write tail/padding bytes without
 * dirtying cache, and the XOR destination needs no per-batch DMA mapping.
 * SATA still maps the staging pages for DMA_TO_DEVICE in the block layer.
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
#include <net/page_pool/helpers.h>

#define XOR_DIO_NAME "xor_dio"

#define XOR_DIO_IOC_MAGIC 'X'
#define XOR_DIO_SET_TARGET _IOW(XOR_DIO_IOC_MAGIC, 1, __s32)
#define XOR_DIO_FINISH _IO(XOR_DIO_IOC_MAGIC, 2)
#define XOR_DIO_RESET _IO(XOR_DIO_IOC_MAGIC, 3)

#define XD_ALIGN PAGE_SIZE
#define XD_MAX_SEGS 1024
#define XD_MAX_CHUNKS 1024
#define XD_MAX_TINIES 1024
#define XD_MAX_SRC_MAPS 1024
#define XD_MAX_STAGING_PAGES 256
#define XD_MIN_STAGING_PAGES 16
#define XD_XOR_TIMEOUT_MS 3000

static unsigned int staging_kb = 512;
module_param(staging_kb, uint, 0444);
MODULE_PARM_DESC(staging_kb, "per-open staging buffer size in KiB (default 512)");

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
	u32 src_off;
	u32 len;
	u32 dst_off;
	dma_addr_t src_dma;
	dma_addr_t dst_dma;
};

struct xd_tiny {
	struct page *src_head;
	u32 src_off;
	u32 dst_off;
	u32 len;
};

struct xd_src_map {
	struct page *head;
	dma_addr_t dma;
	u32 size;
	bool mapped;
};

struct xor_dio_ctx {
	struct mutex lock;
	struct file *target;
	loff_t file_pos;
	u64 stream_len;

	void *staging_vaddr;
	dma_addr_t staging_dma;
	struct page *staging_page0;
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

	for (i = 0; i < ctx->nsrc_maps; i++) {
		struct xd_src_map *m = &ctx->src_maps[i];

		if (m->mapped)
			dma_unmap_page(dev, m->dma, m->size, DMA_TO_DEVICE);
		m->head = NULL;
		m->mapped = false;
	}
	ctx->nsrc_maps = 0;
	ctx->nchunks = 0;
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
		struct page *page = pfn_to_page(page_to_pfn(ctx->staging_page0) + nr);

		bvec_set_page(&ctx->bvecs[nr], page, len, 0);
		nr++;
		off += len;
	}

	iov_iter_bvec(&iter, ITER_SOURCE, ctx->bvecs, nr, write_len);
	while (iov_iter_count(&iter)) {
		ssize_t ret = vfs_iter_write(ctx->target, &iter,
					     &ctx->file_pos, 0);
		if (ret < 0) {
			ctx->poisoned = true;
			return ret;
		}
		if (ret == 0) {
			ctx->poisoned = true;
			return -EIO;
		}
		done += ret;
	}
	if (done != write_len) {
		ctx->poisoned = true;
		return -EIO;
	}
	return 0;
}

static void staging_zero(struct xor_dio_ctx *ctx, u32 from, u32 to)
{
	memset((char *)ctx->staging_vaddr + from, 0, to - from);
}

static void run_tiny_copies(struct xor_dio_ctx *ctx)
{
	u32 i;

	for (i = 0; i < ctx->ntinies; i++) {
		struct xd_tiny *t = &ctx->tinies[i];

		memcpy((char *)ctx->staging_vaddr + t->dst_off,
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
			ch->src_off = abs_off;
			ch->len = s->len;
			ch->dst_off = s->dst_off;
		}
	}
	return 0;
}

static int map_source_chunk(struct xor_dio_ctx *ctx, struct device *dev,
			    struct xd_chunk *ch)
{
	struct page *head = ch->src_head;
	struct xd_src_map *m;
	u32 i;

	/* Consecutive TCP segments usually share one compound page. */
	if (ctx->nsrc_maps && ctx->src_maps[ctx->nsrc_maps - 1].head == head) {
		i = ctx->nsrc_maps - 1;
		goto found;
	}
	for (i = 0; i < ctx->nsrc_maps; i++) {
		if (ctx->src_maps[i].head == head)
			goto found;
	}
	if (ctx->nsrc_maps >= XD_MAX_SRC_MAPS)
		return -E2BIG;
	m = &ctx->src_maps[ctx->nsrc_maps];
	{
		u32 size = PageHead(head) ?
			PAGE_SIZE << compound_order(head) : PAGE_SIZE;
		dma_addr_t dma;

		if (trust_pp_pages && page_pool_page_is_pp(head)) {
			/* Opt-in fast path for plain HTTP page_pool RX pages:
			 * the NIC DMA wrote the page and the CPU never writes
			 * payload bytes. Reject a torn-down/unmapped page.
			 */
			dma = page_pool_get_dma_addr(head);
			if (!dma || dma_mapping_error(dev, dma) ||
			    !page_pool_page_is_pp(head))
				return -EIO;
			m->mapped = false;
		} else {
			dma = dma_map_page(dev, head, 0, size, DMA_TO_DEVICE);
			if (dma_mapping_error(dev, dma))
				return -ENOMEM;
			m->mapped = true;
		}
		m->head = head;
		m->dma = dma;
		m->size = size;
	}
	i = ctx->nsrc_maps++;
found:
	m = &ctx->src_maps[i];
	if (ch->src_off + ch->len > m->size)
		return -EINVAL;
	ch->src_dma = m->dma + ch->src_off;
	ch->dst_dma = ctx->staging_dma + ch->dst_off;
	return 0;
}

static int process_batch(struct xor_dio_ctx *ctx, u32 bytes)
{
	int chan_idx = 0;
	struct device *dev;
	dma_cookie_t cookie = 0;
	u32 i;
	int ret;

	if (!bytes || bytes != ctx->batch_bytes)
		return -EINVAL;

	ctx->nchunks = 0;
	ctx->ntinies = 0;
	ctx->nsrc_maps = 0;
	ret = build_batch(ctx);
	if (ret)
		goto fail_no_dma;

	if (ctx->nchunks) {
		if (xor_nchans > 1)
			chan_idx = atomic_inc_return(&xor_chan_rr) & 1;
		dev = xor_devs[chan_idx];

		mutex_lock(&xor_locks[chan_idx]);
		for (i = 0; i < ctx->nchunks; i++) {
			ret = map_source_chunk(ctx, dev, &ctx->chunks[i]);
			if (ret)
				goto fail_locked;
			ctx->ops[i].dst = ctx->chunks[i].dst_dma;
			ctx->ops[i].src = ctx->chunks[i].src_dma;
			ctx->ops[i].len = ctx->chunks[i].len;
		}

		reinit_completion(&ctx->xor_done);
		ret = mv_xor_memcpy_batch(xor_chans[chan_idx], ctx->ops,
					  ctx->nchunks, xor_dio_cb, ctx, &cookie);
		if (ret)
			goto fail_locked;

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
		release_source_dma(ctx, dev);
		mutex_unlock(&xor_locks[chan_idx]);
	}

	run_tiny_copies(ctx);
	ctx->ntinies = 0;
	release_segs(ctx);

	ctx->filled += bytes;
	ctx->stream_len += bytes;
	if (ctx->filled == ctx->staging_size) {
		ret = flush_pages(ctx, ctx->staging_size);
		ctx->filled = 0;
		if (ret)
			return ret;
	}
	return 0;

fail_locked:
	release_source_dma(ctx, dev);
	mutex_unlock(&xor_locks[chan_idx]);
fail_no_dma:
	ctx->poisoned = true;
	ctx->ntinies = 0;
	release_segs(ctx);
	return ret;
}

static int xor_dio_open(struct inode *inode, struct file *file)
{
	struct xor_dio_ctx *ctx;
	u64 requested;
	u32 pages;

	ctx = kzalloc(sizeof(*ctx), GFP_KERNEL);
	if (!ctx)
		return -ENOMEM;
	mutex_init(&ctx->lock);
	init_completion(&ctx->xor_done);

	requested = (u64)staging_kb * 1024;
	pages = DIV_ROUND_UP(requested, PAGE_SIZE);
	pages = clamp_t(u32, pages, XD_MIN_STAGING_PAGES, XD_MAX_STAGING_PAGES);
	ctx->staging_pages_nr = pages;
	ctx->staging_size = pages * PAGE_SIZE;

	ctx->staging_vaddr = dma_alloc_coherent(xor_devs[0], ctx->staging_size,
						&ctx->staging_dma, GFP_KERNEL);
	if (!ctx->staging_vaddr) {
		pr_err(XOR_DIO_NAME ": dma_alloc_coherent(%u KiB) failed\n",
		       ctx->staging_size >> 10);
		kfree(ctx);
		return -ENOMEM;
	}
	if (is_vmalloc_addr(ctx->staging_vaddr)) {
		pr_err(XOR_DIO_NAME ": coherent staging is not linear; require CMA + !HIGHMEM\n");
		dma_free_coherent(xor_devs[0], ctx->staging_size,
				  ctx->staging_vaddr, ctx->staging_dma);
		kfree(ctx);
		return -EOPNOTSUPP;
	}
	ctx->staging_page0 = virt_to_page(ctx->staging_vaddr);

	ctx->segs = kcalloc(XD_MAX_SEGS, sizeof(*ctx->segs), GFP_KERNEL);
	ctx->chunks = kcalloc(XD_MAX_CHUNKS, sizeof(*ctx->chunks), GFP_KERNEL);
	ctx->tinies = kcalloc(XD_MAX_TINIES, sizeof(*ctx->tinies), GFP_KERNEL);
	ctx->src_maps = kcalloc(XD_MAX_SRC_MAPS, sizeof(*ctx->src_maps), GFP_KERNEL);
	ctx->ops = kcalloc(XD_MAX_CHUNKS, sizeof(*ctx->ops), GFP_KERNEL);
	ctx->bvecs = kcalloc(pages, sizeof(*ctx->bvecs), GFP_KERNEL);
	if (!ctx->segs || !ctx->chunks || !ctx->tinies || !ctx->src_maps ||
	    !ctx->ops || !ctx->bvecs)
		goto fail;
	file->private_data = ctx;
	return 0;
fail:
	kfree(ctx->segs);
	kfree(ctx->chunks);
	kfree(ctx->tinies);
	kfree(ctx->src_maps);
	kfree(ctx->ops);
	kfree(ctx->bvecs);
	dma_free_coherent(xor_devs[0], ctx->staging_size,
			  ctx->staging_vaddr, ctx->staging_dma);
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
	target = ctx->target;
	ctx->target = NULL;
	if (ctx->dma_poisoned) {
		/* Keep ctx, mappings and page refs alive until the hardware
		 * callback has run. Module ref is held for that reason.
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
	kfree(ctx->src_maps);
	kfree(ctx->ops);
	kfree(ctx->bvecs);
	dma_free_coherent(xor_devs[0], ctx->staging_size,
			  ctx->staging_vaddr, ctx->staging_dma);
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
		old = ctx->target;
		ctx->target = target;
		ctx->file_pos = 0;
		ctx->stream_len = 0;
		ctx->filled = 0;
		ctx->poisoned = false;
		mutex_unlock(&ctx->lock);
		if (old)
			fput(old);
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
		if (ctx->poisoned) {
			mutex_unlock(&ctx->lock);
			return -EIO;
		}
		if (ctx->filled) {
			padded = round_up(ctx->filled, XD_ALIGN);
			if (padded > ctx->staging_size) {
				mutex_unlock(&ctx->lock);
				return -EINVAL;
			}
			staging_zero(ctx, ctx->filled, padded);
			ret2 = flush_pages(ctx, padded);
			ctx->filled = 0;
			if (ret2) {
				mutex_unlock(&ctx->lock);
				return ret2;
			}
		}
		mutex_unlock(&ctx->lock);
		break;
	}
	case XOR_DIO_RESET: {
		struct file *old;

		mutex_lock(&ctx->lock);
		if (ctx->dma_poisoned) {
			mutex_unlock(&ctx->lock);
			return -EIO;
		}
		old = ctx->target;
		ctx->target = NULL;
		ctx->file_pos = 0;
		ctx->stream_len = 0;
		ctx->filled = 0;
		ctx->poisoned = false;
		ctx->ntinies = 0;
		mutex_unlock(&ctx->lock);
		if (old)
			fput(old);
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
	if (ctx->filled == ctx->staging_size) {
		int err = flush_pages(ctx, ctx->staging_size);
		ctx->filled = 0;
		if (err) {
			mutex_unlock(&ctx->lock);
			return err;
		}
	}
	want = min_t(size_t, len, ctx->staging_size - ctx->filled);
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
		u32 space = ctx->staging_size - ctx->filled;
		u32 chunk;
		size_t copied;

		if (!space) {
			int err = flush_pages(ctx, ctx->staging_size);
			ctx->filled = 0;
			if (err) {
				mutex_unlock(&ctx->lock);
				return err;
			}
			space = ctx->staging_size;
		}
		chunk = min_t(u32, space, iov_iter_count(from));
		copied = copy_from_iter((char *)ctx->staging_vaddr + ctx->filled,
					chunk, from);
		if (!copied) {
			ctx->poisoned = true;
			mutex_unlock(&ctx->lock);
			return -EFAULT;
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
	pr_info(XOR_DIO_NAME ": %d channel(s), using %s, staging_kb=%u, trust_pp=%d\n",
		xor_nchans, dma_chan_name(xor_chans[0]), staging_kb, trust_pp_pages);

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
MODULE_DESCRIPTION("Kirkwood XOR DMA splice-to-O_DIRECT bounce sink");
