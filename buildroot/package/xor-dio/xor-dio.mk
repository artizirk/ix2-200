XOR_DIO_SITE = $(BR2_EXTERNAL_IX2_200_PATH)/../xor-dio
XOR_DIO_SITE_METHOD = local

define XOR_DIO_CLEAN_STALE
	rm -f $(@D)/*.o $(@D)/*.ko $(@D)/*.mod $(@D)/*.mod.c $(@D)/.*.cmd $(@D)/Module.symvers $(@D)/modules.order
endef
XOR_DIO_PRE_BUILD_HOOKS += XOR_DIO_CLEAN_STALE

$(eval $(kernel-module))
$(eval $(generic-package))
