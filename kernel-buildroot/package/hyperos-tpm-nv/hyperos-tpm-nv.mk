################################################################################
# hyperos-tpm-nv
################################################################################
HYPEROS_TPM_NV_VERSION = 0.1.0
HYPEROS_TPM_NV_SITE = $(BR2_EXTERNAL_HYPEROS_PATH)/package/hyperos-tpm-nv/src
HYPEROS_TPM_NV_SITE_METHOD = local
HYPEROS_TPM_NV_LICENSE = MIT OR Apache-2.0

define HYPEROS_TPM_NV_BUILD_CMDS
	$(TARGET_CC) $(TARGET_CFLAGS) $(TARGET_LDFLAGS) \
		-std=c99 -O2 -Wall -Wextra -Werror \
		$(@D)/hyperos-tpm-nv.c -o $(@D)/hyperos-tpm-nv
endef

define HYPEROS_TPM_NV_INSTALL_TARGET_CMDS
	$(INSTALL) -D -m 0755 \
		$(@D)/hyperos-tpm-nv \
		$(TARGET_DIR)/usr/sbin/hyperos-tpm-nv
endef

$(eval $(generic-package))
