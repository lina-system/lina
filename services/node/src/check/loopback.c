// Loaded into the programs of a macOS command check. The sandbox profile allows only the ports in LINA_LOOPBACK_PORTS,
// and macOS would assign another one to a TCP socket that binds a loopback address with port zero. Give it a free one
// of those ports instead. This confines nothing: every bind still passes the profile.

#include <errno.h>
#include <netinet/in.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>

static in_port_t *unassigned_port(struct sockaddr_storage *address) {
    if (address->ss_family == AF_INET) {
        struct sockaddr_in *in = (struct sockaddr_in *)address;
        if (in->sin_addr.s_addr == htonl(INADDR_LOOPBACK) && in->sin_port == 0) return &in->sin_port;
    } else if (address->ss_family == AF_INET6) {
        struct sockaddr_in6 *in6 = (struct sockaddr_in6 *)address;
        if (IN6_IS_ADDR_LOOPBACK(&in6->sin6_addr) && in6->sin6_port == 0) return &in6->sin6_port;
    }
    return NULL;
}

static int bind_leased(int fd, const struct sockaddr *address, socklen_t length) {
    const char *next = getenv("LINA_LOOPBACK_PORTS");
    struct sockaddr_storage copy = {0};
    int type = 0;
    socklen_t size = sizeof(type);
    if (next == NULL || address == NULL || length > sizeof(copy) ||
        getsockopt(fd, SOL_SOCKET, SO_TYPE, &type, &size) != 0 || type != SOCK_STREAM) {
        return bind(fd, address, length);
    }
    memcpy(&copy, address, length);
    in_port_t *port = unassigned_port(&copy);
    if (port == NULL) return bind(fd, address, length);

    // The node holds the wildcard address of each port, which SO_REUSEADDR lets a loopback address join. With
    // SO_REUSEPORT the socket could share a port with another listener of the check, which port zero never does.
    int on = 1, off = 0, shared = 0;
    size = sizeof(shared);
    if (getsockopt(fd, SOL_SOCKET, SO_REUSEPORT, &shared, &size) != 0 ||
        setsockopt(fd, SOL_SOCKET, SO_REUSEPORT, &off, sizeof(off)) != 0 ||
        setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &on, sizeof(on)) != 0) {
        return -1;
    }
    int result = -1;
    errno = EADDRINUSE;
    while (*next != '\0' && result != 0 && errno == EADDRINUSE) {
        char *end;
        *port = htons((in_port_t)strtoul(next, &end, 10));
        next = *end == ',' ? end + 1 : end;
        result = bind(fd, (struct sockaddr *)&copy, length);
    }
    int error = errno;
    if (shared) setsockopt(fd, SOL_SOCKET, SO_REUSEPORT, &on, sizeof(on));
    errno = error;
    return result;
}

__attribute__((used, section("__DATA,__interpose"))) static const struct {
    int (*replacement)(int, const struct sockaddr *, socklen_t);
    int (*original)(int, const struct sockaddr *, socklen_t);
} interpose = {bind_leased, bind};
