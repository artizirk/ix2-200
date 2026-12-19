BUILDROOT_VERSION ?= 2026.02.3
BUILDROOT_DIR := $(CURDIR)/upstream
OUTPUT_DIR ?= $(CURDIR)/output
BR2_EXTERNAL_DIR := $(CURDIR)
BR2_DEFCONFIG ?= $(BR2_EXTERNAL_DIR)/configs/ix2_200_debug_defconfig
BUILDROOT_URL ?= https://github.com/buildroot/buildroot.git

BUILDROOT_MAKE = $(MAKE) -C $(BUILDROOT_DIR) \
	O=$(OUTPUT_DIR) \
	BR2_EXTERNAL=$(BR2_EXTERNAL_DIR)

.PHONY: all upstream defconfig menuconfig olddefconfig savedefconfig \
	linux-rebuild busybox-rebuild clean distclean

all: upstream
	@if [ ! -f $(OUTPUT_DIR)/.config ] || \
	    [ $(BR2_DEFCONFIG) -nt $(OUTPUT_DIR)/.config ]; then \
		echo "Updating configuration from $(BR2_DEFCONFIG)"; \
		$(BUILDROOT_MAKE) ix2_200_debug_defconfig; \
	fi
	$(BUILDROOT_MAKE)

upstream: $(BUILDROOT_DIR)/Makefile
	@if ! grep -q 'enable-ktls' $(BUILDROOT_DIR)/package/libopenssl/libopenssl.mk; then \
		echo "Applying kTLS OpenSSL build patch"; \
		git -C $(BUILDROOT_DIR) apply $(CURDIR)/patches/0001-libopenssl-enable-ktls.patch; \
	fi

$(BUILDROOT_DIR)/Makefile:
	git clone --branch $(BUILDROOT_VERSION) --depth 1 \
		$(BUILDROOT_URL) $(BUILDROOT_DIR)

defconfig: upstream
	$(BUILDROOT_MAKE) ix2_200_debug_defconfig

menuconfig: upstream
	$(BUILDROOT_MAKE) menuconfig

olddefconfig: upstream
	$(BUILDROOT_MAKE) olddefconfig

savedefconfig: upstream
	$(BUILDROOT_MAKE) savedefconfig BR2_DEFCONFIG=$(BR2_DEFCONFIG)

linux-rebuild: upstream
	$(BUILDROOT_MAKE) linux-rebuild

busybox-rebuild: upstream
	$(BUILDROOT_MAKE) busybox-rebuild

clean: upstream
	$(BUILDROOT_MAKE) clean

distclean: upstream
	$(BUILDROOT_MAKE) distclean
