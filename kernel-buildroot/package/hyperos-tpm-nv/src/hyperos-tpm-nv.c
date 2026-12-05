/*
 * hyperos-tpm-nv — Minimal zero-dependency TPM 2.0 NV monotonic counter helper.
 *
 * Implements standard TCG TPM 2.0 Library Specification (Part 2 & Part 3) binary
 * command framing directly over Linux's in-kernel TPM 2.0 resource manager
 * (`/dev/tpmrm0`), avoiding heavy runtime dependencies (libcurl/tpm2-tss) on the
 * 4 GB HyperOS host.
 *
 * Commands:
 *   probe [--device PATH | --socket PATH] [--index HEX]
 *   init-counter [--device PATH | --socket PATH] [--index HEX]
 *   read-counter [--device PATH | --socket PATH] [--index HEX]
 *   increment-counter [--device PATH | --socket PATH] [--index HEX] --target N
 */

#define _POSIX_C_SOURCE 200809L

#include <errno.h>
#include <fcntl.h>
#include <inttypes.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>

#define DEFAULT_TPM_DEVICE "/dev/tpmrm0"
#define DEFAULT_NV_INDEX   0x01400001u
#define MAX_INCREMENT_STEP 32u
#define MAX_TPM_BUF        1024u

/* TCG TPM 2.0 constants */
#define TPM_ST_NO_SESSIONS    0x8001u
#define TPM_ST_SESSIONS       0x8002u
#define TPM_RH_OWNER          0x40000001u
#define TPM_RS_PW             0x40000009u
#define TPM_ALG_SHA256        0x000Bu

#define TPM_CC_NV_DEFINE_SPACE 0x0000012Au
#define TPM_CC_NV_INCREMENT    0x00000134u
#define TPM_CC_NV_READ         0x0000014Eu
#define TPM_CC_NV_READ_PUBLIC  0x00000169u

#define TPM_RC_SUCCESS         0x00000000u
#define TPM_RC_NV_UNINITIALIZED 0x0000014Au
#define TPM_RC_NV_DEFINED      0x0000014Cu
#define TPM_RC_HANDLE_MASK     0x000000FFu
#define TPM_RC_HANDLE          0x0000008Bu

/* TPMA_NV attributes for a 64-bit monotonic counter */
#define TPMA_NV_OWNERWRITE     (1u << 1)
#define TPMA_NV_AUTHWRITE      (1u << 2)
#define TPMA_NV_NT_SHIFT       4u
#define TPMA_NV_NT_MASK        (0xFu << TPMA_NV_NT_SHIFT)
#define TPM_NT_COUNTER         1u
#define TPMA_NV_OWNERREAD      (1u << 17)
#define TPMA_NV_AUTHREAD       (1u << 18)
#define TPMA_NV_NO_DA          (1u << 25)
#define TPMA_NV_WRITTEN        (1u << 29)

#define HYPEROS_COUNTER_ATTRS \
    (TPMA_NV_OWNERWRITE | TPMA_NV_AUTHWRITE | \
     (TPM_NT_COUNTER << TPMA_NV_NT_SHIFT) | \
     TPMA_NV_OWNERREAD | TPMA_NV_AUTHREAD | TPMA_NV_NO_DA)

struct tpm_transport {
    const char *device_path;
    const char *socket_path;
};

static void put_be16(uint8_t *p, uint16_t v) {
    p[0] = (uint8_t)((v >> 8) & 0xFFu);
    p[1] = (uint8_t)(v & 0xFFu);
}

static void put_be32(uint8_t *p, uint32_t v) {
    p[0] = (uint8_t)((v >> 24) & 0xFFu);
    p[1] = (uint8_t)((v >> 16) & 0xFFu);
    p[2] = (uint8_t)((v >> 8) & 0xFFu);
    p[3] = (uint8_t)(v & 0xFFu);
}

static uint16_t get_be16(const uint8_t *p) {
    return (uint16_t)(((uint16_t)p[0] << 8) | (uint16_t)p[1]);
}

static uint32_t get_be32(const uint8_t *p) {
    return ((uint32_t)p[0] << 24) | ((uint32_t)p[1] << 16) |
           ((uint32_t)p[2] << 8) | (uint32_t)p[3];
}

static uint64_t get_be64(const uint8_t *p) {
    return ((uint64_t)get_be32(p) << 32) | (uint64_t)get_be32(p + 4);
}

static size_t append_pw_session(uint8_t *buf) {
    /* authorizationSize = 9: sessionHandle(4) + nonce(2) + attrs(1) + hmac(2) */
    put_be32(buf, 9u);
    put_be32(buf + 4, TPM_RS_PW);
    put_be16(buf + 8, 0u);
    buf[10] = 0x01u; /* continueSession */
    put_be16(buf + 11, 0u);
    return 13u;
}

static int open_transport(const struct tpm_transport *t) {
    if (t->socket_path != NULL) {
        int fd = socket(AF_UNIX, SOCK_STREAM, 0);
        if (fd < 0) {
            fprintf(stderr, "hyperos-tpm-nv: socket failed: %s\n", strerror(errno));
            return -1;
        }
        struct sockaddr_un addr;
        memset(&addr, 0, sizeof(addr));
        addr.sun_family = AF_UNIX;
        if (strlen(t->socket_path) >= sizeof(addr.sun_path)) {
            fprintf(stderr, "hyperos-tpm-nv: socket path too long\n");
            close(fd);
            return -1;
        }
        memcpy(addr.sun_path, t->socket_path, strlen(t->socket_path) + 1);
        if (connect(fd, (struct sockaddr *)&addr, sizeof(addr)) != 0) {
            fprintf(stderr, "hyperos-tpm-nv: connect %s failed: %s\n",
                    t->socket_path, strerror(errno));
            close(fd);
            return -1;
        }
        return fd;
    }

    int fd = open(t->device_path, O_RDWR | O_NOFOLLOW);
    if (fd < 0) {
        fprintf(stderr, "hyperos-tpm-nv: open %s failed: %s\n",
                t->device_path, strerror(errno));
        return -1;
    }
    return fd;
}

static int tpm_transact(
    const struct tpm_transport *t,
    const uint8_t *cmd,
    size_t cmd_len,
    uint8_t *rsp,
    size_t rsp_cap,
    size_t *rsp_len_out,
    uint32_t *rc_out
) {
    if (cmd_len < 10u || cmd_len > MAX_TPM_BUF || rsp_cap < 10u) {
        return -1;
    }
    int fd = open_transport(t);
    if (fd < 0) {
        return -1;
    }

    size_t sent = 0;
    while (sent < cmd_len) {
        ssize_t n = write(fd, cmd + sent, cmd_len - sent);
        if (n <= 0) {
            if (n < 0 && errno == EINTR) {
                continue;
            }
            fprintf(stderr, "hyperos-tpm-nv: write failed: %s\n", strerror(errno));
            close(fd);
            return -1;
        }
        sent += (size_t)n;
    }

    size_t recvd = 0;
    size_t expected = 10u;
    while (recvd < expected) {
        ssize_t n = read(fd, rsp + recvd, rsp_cap - recvd);
        if (n <= 0) {
            if (n < 0 && errno == EINTR) {
                continue;
            }
            fprintf(stderr, "hyperos-tpm-nv: short read from TPM (%zu/%zu bytes)\n",
                    recvd, expected);
            close(fd);
            return -1;
        }
        recvd += (size_t)n;
        if (recvd >= 10u && expected == 10u) {
            uint32_t declared = get_be32(rsp + 2);
            if (declared < 10u || declared > rsp_cap) {
                fprintf(stderr, "hyperos-tpm-nv: invalid TPM response size %" PRIu32 "\n",
                        declared);
                close(fd);
                return -1;
            }
            expected = (size_t)declared;
        }
    }

    close(fd);
    *rsp_len_out = recvd;
    *rc_out = get_be32(rsp + 6);
    return 0;
}

static int tpm_nv_read_public(
    const struct tpm_transport *t,
    uint32_t nv_index,
    uint32_t *attrs_out,
    uint16_t *data_size_out,
    uint32_t *rc_out
) {
    uint8_t cmd[14];
    put_be16(cmd, TPM_ST_NO_SESSIONS);
    put_be32(cmd + 2, sizeof(cmd));
    put_be32(cmd + 6, TPM_CC_NV_READ_PUBLIC);
    put_be32(cmd + 10, nv_index);

    uint8_t rsp[MAX_TPM_BUF];
    size_t rsp_len = 0;
    if (tpm_transact(t, cmd, sizeof(cmd), rsp, sizeof(rsp), &rsp_len, rc_out) != 0) {
        return -1;
    }
    if (*rc_out != TPM_RC_SUCCESS) {
        return 0;
    }

    /* Parse TPM2B_NV_PUBLIC starting at offset 10 */
    if (rsp_len < 12u) {
        fprintf(stderr, "hyperos-tpm-nv: truncated NV_ReadPublic response\n");
        return -1;
    }
    uint16_t pub_size = get_be16(rsp + 10);
    if (pub_size < 14u || (size_t)(12u + pub_size) > rsp_len) {
        fprintf(stderr, "hyperos-tpm-nv: malformed TPM2B_NV_PUBLIC\n");
        return -1;
    }
    const uint8_t *p = rsp + 12;
    uint32_t reported_idx = get_be32(p);
    if (reported_idx != nv_index) {
        fprintf(stderr, "hyperos-tpm-nv: NV index mismatch 0x%08" PRIx32 "\n", reported_idx);
        return -1;
    }
    uint32_t attrs = get_be32(p + 6);
    uint16_t policy_size = get_be16(p + 10);
    if ((size_t)(12u + policy_size + 2u) > (size_t)pub_size) {
        fprintf(stderr, "hyperos-tpm-nv: malformed NV authPolicy size\n");
        return -1;
    }
    uint16_t data_size = get_be16(p + 12u + policy_size);
    *attrs_out = attrs;
    *data_size_out = data_size;
    return 0;
}

static int tpm_nv_define_counter(
    const struct tpm_transport *t,
    uint32_t nv_index,
    uint32_t *rc_out
) {
    uint8_t cmd[64];
    size_t pos = 0;

    put_be16(cmd + pos, TPM_ST_SESSIONS); pos += 2;
    pos += 4; /* commandSize filled below */
    put_be32(cmd + pos, TPM_CC_NV_DEFINE_SPACE); pos += 4;
    put_be32(cmd + pos, TPM_RH_OWNER); pos += 4;
    pos += append_pw_session(cmd + pos);
    put_be16(cmd + pos, 0u); pos += 2; /* empty TPM2B_AUTH */

    /* TPM2B_NV_PUBLIC: size(2)=14, nvIndex(4), nameAlg(2), attrs(4), policy(2)=0, dataSize(2)=8 */
    put_be16(cmd + pos, 14u); pos += 2;
    put_be32(cmd + pos, nv_index); pos += 4;
    put_be16(cmd + pos, TPM_ALG_SHA256); pos += 2;
    put_be32(cmd + pos, HYPEROS_COUNTER_ATTRS); pos += 4;
    put_be16(cmd + pos, 0u); pos += 2; /* empty authPolicy */
    put_be16(cmd + pos, 8u); pos += 2; /* 64-bit counter */

    put_be32(cmd + 2, (uint32_t)pos);

    uint8_t rsp[MAX_TPM_BUF];
    size_t rsp_len = 0;
    return tpm_transact(t, cmd, pos, rsp, sizeof(rsp), &rsp_len, rc_out);
}

static int tpm_nv_increment(
    const struct tpm_transport *t,
    uint32_t nv_index,
    uint32_t *rc_out
) {
    uint8_t cmd[40];
    size_t pos = 0;

    put_be16(cmd + pos, TPM_ST_SESSIONS); pos += 2;
    pos += 4; /* commandSize */
    put_be32(cmd + pos, TPM_CC_NV_INCREMENT); pos += 4;
    put_be32(cmd + pos, nv_index); pos += 4; /* authHandle */
    put_be32(cmd + pos, nv_index); pos += 4; /* nvIndex */
    pos += append_pw_session(cmd + pos);
    put_be32(cmd + 2, (uint32_t)pos);

    uint8_t rsp[MAX_TPM_BUF];
    size_t rsp_len = 0;
    return tpm_transact(t, cmd, pos, rsp, sizeof(rsp), &rsp_len, rc_out);
}

static int tpm_nv_read_u64(
    const struct tpm_transport *t,
    uint32_t nv_index,
    uint64_t *value_out,
    uint32_t *rc_out
) {
    uint8_t cmd[48];
    size_t pos = 0;

    put_be16(cmd + pos, TPM_ST_SESSIONS); pos += 2;
    pos += 4; /* commandSize */
    put_be32(cmd + pos, TPM_CC_NV_READ); pos += 4;
    put_be32(cmd + pos, nv_index); pos += 4; /* authHandle */
    put_be32(cmd + pos, nv_index); pos += 4; /* nvIndex */
    pos += append_pw_session(cmd + pos);
    put_be16(cmd + pos, 8u); pos += 2; /* size */
    put_be16(cmd + pos, 0u); pos += 2; /* offset */
    put_be32(cmd + 2, (uint32_t)pos);

    uint8_t rsp[MAX_TPM_BUF];
    size_t rsp_len = 0;
    if (tpm_transact(t, cmd, pos, rsp, sizeof(rsp), &rsp_len, rc_out) != 0) {
        return -1;
    }
    if (*rc_out != TPM_RC_SUCCESS) {
        return 0;
    }
    /* TPM_ST_SESSIONS response: header(10) + paramSize(4) + TPM2B_MAX_NV_BUFFER(2 + 8) */
    if (rsp_len < 24u) {
        fprintf(stderr, "hyperos-tpm-nv: truncated NV_Read response\n");
        return -1;
    }
    uint16_t data_len = get_be16(rsp + 14);
    if (data_len != 8u) {
        fprintf(stderr, "hyperos-tpm-nv: expected 8-byte counter, got %" PRIu16 "\n", data_len);
        return -1;
    }
    *value_out = get_be64(rsp + 16);
    return 0;
}

static bool parse_hex_u32(const char *s, uint32_t *out) {
    char *end = NULL;
    errno = 0;
    unsigned long v = strtoul(s, &end, 16);
    if (errno != 0 || end == s || *end != '\0' || v > 0xFFFFFFFFul) {
        return false;
    }
    *out = (uint32_t)v;
    return true;
}

static bool parse_dec_u64(const char *s, uint64_t *out) {
    if (s == NULL || *s == '\0' || *s == '-') {
        return false;
    }
    char *end = NULL;
    errno = 0;
    unsigned long long v = strtoull(s, &end, 10);
    if (errno != 0 || end == s || *end != '\0') {
        return false;
    }
    *out = (uint64_t)v;
    return true;
}

static void usage(void) {
    fprintf(stderr,
        "Usage: hyperos-tpm-nv <command> [options]\n"
        "\n"
        "Commands:\n"
        "  probe                              Check TPM 2.0 NV counter index status\n"
        "  init-counter                       Define and initialize monotonic NV counter\n"
        "  read-counter                       Print current 64-bit NV counter value\n"
        "  increment-counter --target <N>     Advance monotonic NV counter up to N\n"
        "\n"
        "Options:\n"
        "  --device <PATH>    TPM 2.0 resource manager device (default: %s)\n"
        "  --socket <PATH>    Unix stream socket (testing mock TPM responder)\n"
        "  --index <HEX>      TPM NV index (default: 0x%08x)\n"
        "  --target <N>       Target monotonic epoch for increment-counter\n",
        DEFAULT_TPM_DEVICE, DEFAULT_NV_INDEX);
}

int main(int argc, char **argv) {
    if (argc < 2 || strcmp(argv[1], "-h") == 0 || strcmp(argv[1], "--help") == 0) {
        usage();
        return (argc < 2) ? 2 : 0;
    }

    const char *cmd = argv[1];
    struct tpm_transport t = {
        .device_path = DEFAULT_TPM_DEVICE,
        .socket_path = NULL,
    };
    uint32_t nv_index = DEFAULT_NV_INDEX;
    bool has_target = false;
    uint64_t target = 0;

    for (int i = 2; i < argc; i++) {
        if (strcmp(argv[i], "--device") == 0 && i + 1 < argc) {
            t.device_path = argv[++i];
            t.socket_path = NULL;
        } else if (strcmp(argv[i], "--socket") == 0 && i + 1 < argc) {
            t.socket_path = argv[++i];
        } else if (strcmp(argv[i], "--index") == 0 && i + 1 < argc) {
            if (!parse_hex_u32(argv[++i], &nv_index) || (nv_index >> 24) != 0x01u) {
                fprintf(stderr, "hyperos-tpm-nv: invalid TPM NV index (must be 0x01xxxxxx)\n");
                return 2;
            }
        } else if (strcmp(argv[i], "--target") == 0 && i + 1 < argc) {
            if (!parse_dec_u64(argv[++i], &target) || target == 0) {
                fprintf(stderr, "hyperos-tpm-nv: --target must be a positive integer\n");
                return 2;
            }
            has_target = true;
        } else {
            fprintf(stderr, "hyperos-tpm-nv: unknown or incomplete option: %s\n", argv[i]);
            return 2;
        }
    }

    uint32_t rc = 0;
    if (strcmp(cmd, "probe") == 0) {
        uint32_t attrs = 0;
        uint16_t dsize = 0;
        if (tpm_nv_read_public(&t, nv_index, &attrs, &dsize, &rc) != 0) {
            return 1;
        }
        if (rc == TPM_RC_SUCCESS) {
            uint32_t nt = (attrs & TPMA_NV_NT_MASK) >> TPMA_NV_NT_SHIFT;
            bool written = (attrs & TPMA_NV_WRITTEN) != 0;
            printf("index=0x%08" PRIx32 " defined=yes counter=%s written=%s size=%" PRIu16 "\n",
                   nv_index,
                   (nt == TPM_NT_COUNTER) ? "yes" : "no",
                   written ? "yes" : "no",
                   dsize);
            return (nt == TPM_NT_COUNTER && dsize == 8u) ? 0 : 1;
        }
        if ((rc & TPM_RC_HANDLE_MASK) == TPM_RC_HANDLE) {
            printf("index=0x%08" PRIx32 " defined=no\n", nv_index);
            return 0;
        }
        fprintf(stderr, "hyperos-tpm-nv: TPM2_NV_ReadPublic failed: rc=0x%08" PRIx32 "\n", rc);
        return 1;
    }

    if (strcmp(cmd, "init-counter") == 0) {
        if (tpm_nv_define_counter(&t, nv_index, &rc) != 0) {
            return 1;
        }
        if (rc != TPM_RC_SUCCESS && rc != TPM_RC_NV_DEFINED) {
            fprintf(stderr, "hyperos-tpm-nv: TPM2_NV_DefineSpace failed: rc=0x%08" PRIx32 "\n", rc);
            return 1;
        }
        uint32_t attrs = 0;
        uint16_t dsize = 0;
        if (tpm_nv_read_public(&t, nv_index, &attrs, &dsize, &rc) != 0 || rc != TPM_RC_SUCCESS) {
            fprintf(stderr, "hyperos-tpm-nv: failed to inspect NV index after define\n");
            return 1;
        }
        if (((attrs & TPMA_NV_NT_MASK) >> TPMA_NV_NT_SHIFT) != TPM_NT_COUNTER || dsize != 8u) {
            fprintf(stderr, "hyperos-tpm-nv: NV index 0x%08" PRIx32 " is not an 8-byte TPM counter\n", nv_index);
            return 1;
        }
        if ((attrs & TPMA_NV_WRITTEN) == 0) {
            /* First TPM2_NV_Increment initializes a newly defined counter so NV_Read succeeds. */
            if (tpm_nv_increment(&t, nv_index, &rc) != 0 || rc != TPM_RC_SUCCESS) {
                fprintf(stderr, "hyperos-tpm-nv: initial TPM2_NV_Increment failed: rc=0x%08" PRIx32 "\n", rc);
                return 1;
            }
        }
        uint64_t val = 0;
        if (tpm_nv_read_u64(&t, nv_index, &val, &rc) != 0 || rc != TPM_RC_SUCCESS) {
            fprintf(stderr, "hyperos-tpm-nv: NV_Read after init failed: rc=0x%08" PRIx32 "\n", rc);
            return 1;
        }
        printf("%" PRIu64 "\n", val);
        return 0;
    }

    if (strcmp(cmd, "read-counter") == 0) {
        uint32_t attrs = 0;
        uint16_t dsize = 0;
        if (tpm_nv_read_public(&t, nv_index, &attrs, &dsize, &rc) != 0) {
            return 1;
        }
        if (rc != TPM_RC_SUCCESS) {
            fprintf(stderr, "hyperos-tpm-nv: NV counter 0x%08" PRIx32 " unavailable (rc=0x%08" PRIx32 ")\n",
                    nv_index, rc);
            return 1;
        }
        if (((attrs & TPMA_NV_NT_MASK) >> TPMA_NV_NT_SHIFT) != TPM_NT_COUNTER || dsize != 8u) {
            fprintf(stderr, "hyperos-tpm-nv: NV index 0x%08" PRIx32 " is not an 8-byte TPM counter\n", nv_index);
            return 1;
        }
        uint64_t val = 0;
        if (tpm_nv_read_u64(&t, nv_index, &val, &rc) != 0 || rc != TPM_RC_SUCCESS) {
            if (rc == TPM_RC_NV_UNINITIALIZED) {
                fprintf(stderr, "hyperos-tpm-nv: NV counter 0x%08" PRIx32 " is uninitialized\n", nv_index);
            } else {
                fprintf(stderr, "hyperos-tpm-nv: TPM2_NV_Read failed: rc=0x%08" PRIx32 "\n", rc);
            }
            return 1;
        }
        printf("%" PRIu64 "\n", val);
        return 0;
    }

    if (strcmp(cmd, "increment-counter") == 0) {
        if (!has_target) {
            fprintf(stderr, "hyperos-tpm-nv: increment-counter requires --target <N>\n");
            return 2;
        }
        uint32_t attrs = 0;
        uint16_t dsize = 0;
        if (tpm_nv_read_public(&t, nv_index, &attrs, &dsize, &rc) != 0 || rc != TPM_RC_SUCCESS) {
            fprintf(stderr, "hyperos-tpm-nv: NV counter 0x%08" PRIx32 " not defined\n", nv_index);
            return 1;
        }
        if (((attrs & TPMA_NV_NT_MASK) >> TPMA_NV_NT_SHIFT) != TPM_NT_COUNTER || dsize != 8u) {
            fprintf(stderr, "hyperos-tpm-nv: NV index 0x%08" PRIx32 " is not an 8-byte TPM counter\n", nv_index);
            return 1;
        }
        uint64_t cur = 0;
        if (tpm_nv_read_u64(&t, nv_index, &cur, &rc) != 0 || rc != TPM_RC_SUCCESS) {
            fprintf(stderr, "hyperos-tpm-nv: failed to read NV counter before increment (rc=0x%08" PRIx32 ")\n", rc);
            return 1;
        }
        if (target < cur) {
            fprintf(stderr, "hyperos-tpm-nv: anti-rollback violation: target %" PRIu64 " < TPM NV counter %" PRIu64 "\n",
                    target, cur);
            return 1;
        }
        uint64_t delta = target - cur;
        if (delta > MAX_INCREMENT_STEP) {
            fprintf(stderr, "hyperos-tpm-nv: refusing excessive TPM NV counter jump (%" PRIu64 " > %u)\n",
                    delta, MAX_INCREMENT_STEP);
            return 1;
        }
        for (uint64_t step = 0; step < delta; step++) {
            if (tpm_nv_increment(&t, nv_index, &rc) != 0 || rc != TPM_RC_SUCCESS) {
                fprintf(stderr, "hyperos-tpm-nv: TPM2_NV_Increment failed at step %" PRIu64 ": rc=0x%08" PRIx32 "\n",
                        step, rc);
                return 1;
            }
        }
        uint64_t after = 0;
        if (tpm_nv_read_u64(&t, nv_index, &after, &rc) != 0 || rc != TPM_RC_SUCCESS) {
            fprintf(stderr, "hyperos-tpm-nv: failed to verify NV counter after increment\n");
            return 1;
        }
        if (after < target) {
            fprintf(stderr, "hyperos-tpm-nv: TPM NV counter verification failed (%" PRIu64 " < %" PRIu64 ")\n",
                    after, target);
            return 1;
        }
        printf("%" PRIu64 "\n", after);
        return 0;
    }

    fprintf(stderr, "hyperos-tpm-nv: unknown command: %s\n", cmd);
    usage();
    return 2;
}
