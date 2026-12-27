#include <bsm/libbsm.h>
#include <IOSurface/IOSurface.h>
#include <mach/mach.h>
#include <servers/bootstrap.h>
#include <sys/fileport.h>
#include <unistd.h>

#include <cerrno>
#include <cstddef>
#include <cstdint>

namespace {
enum : mach_msg_id_t { Hello = 1, Peer = 2, Source = 3, OutputSurface = 4 };

struct Message {
    mach_msg_header_t header;
    mach_msg_body_t body;
    mach_msg_port_descriptor_t right;
    uint32_t ticket_low;
    uint32_t ticket_high;
};
struct Incoming {
    Message message;
    mach_msg_audit_trailer_t audit;
};
static_assert(offsetof(Incoming, audit) == sizeof(Message));

int send_right(mach_port_t to, mach_port_t right, mach_msg_type_name_t disposition,
               mach_msg_id_t kind, uint64_t ticket, mach_msg_timeout_t timeout) {
    Message message{};
    message.header.msgh_bits =
        MACH_MSGH_BITS_COMPLEX | MACH_MSGH_BITS(MACH_MSG_TYPE_COPY_SEND, 0);
    message.header.msgh_size = sizeof(message);
    message.header.msgh_remote_port = to;
    message.header.msgh_id = kind;
    message.body.msgh_descriptor_count = 1;
    message.right.name = right;
    message.right.disposition = disposition;
    message.right.type = MACH_MSG_PORT_DESCRIPTOR;
    message.ticket_low = static_cast<uint32_t>(ticket);
    message.ticket_high = static_cast<uint32_t>(ticket >> 32);
    return mach_msg(&message.header, MACH_SEND_MSG | MACH_SEND_TIMEOUT,
                    sizeof(message), 0, MACH_PORT_NULL, timeout, MACH_PORT_NULL);
}

int receive_right(mach_port_t port, pid_t sender, mach_msg_id_t kind,
                  uint64_t ticket, mach_msg_timeout_t timeout, mach_port_t *out) {
    Incoming packet{};
    const auto options = MACH_RCV_MSG | MACH_RCV_TIMEOUT
        | MACH_RCV_TRAILER_TYPE(MACH_MSG_TRAILER_FORMAT_0)
        | MACH_RCV_TRAILER_ELEMENTS(MACH_RCV_TRAILER_AUDIT);
    auto &message = packet.message;
    auto status = mach_msg(&message.header, options, 0, sizeof(packet), port,
                           timeout, MACH_PORT_NULL);
    if (status != MACH_MSG_SUCCESS) {
        return status;
    }
    if (message.header.msgh_size != sizeof(message)
        || !(message.header.msgh_bits & MACH_MSGH_BITS_COMPLEX)
        || message.header.msgh_id != kind
        || message.body.msgh_descriptor_count != 1
        || message.right.type != MACH_MSG_PORT_DESCRIPTOR
        || message.right.disposition != MACH_MSG_TYPE_PORT_SEND
        || !MACH_PORT_VALID(message.right.name)
        || message.ticket_low != static_cast<uint32_t>(ticket)
        || message.ticket_high != static_cast<uint32_t>(ticket >> 32)
        || packet.audit.msgh_trailer_type != MACH_MSG_TRAILER_FORMAT_0
        || packet.audit.msgh_trailer_size < sizeof(packet.audit)
        || audit_token_to_pid(packet.audit.msgh_audit) != sender) {
        mach_msg_destroy(&message.header);
        return EPROTO;
    }
    // The exact accepted envelope has one ordinary send right. No reply
    // port, voucher or other resources may escape this receive.
    if (MACH_PORT_VALID(message.header.msgh_remote_port)
        || MACH_PORT_VALID(message.header.msgh_voucher_port)) {
        mach_msg_destroy(&message.header);
        return EPROTO;
    }
    *out = message.right.name;
    return 0;
}

void drop_receive(mach_port_t port) {
    if (MACH_PORT_VALID(port)) {
        mach_port_mod_refs(mach_task_self(), port, MACH_PORT_RIGHT_RECEIVE, -1);
    }
}
void drop_send(mach_port_t port) {
    if (MACH_PORT_VALID(port)) {
        mach_port_deallocate(mach_task_self(), port);
    }
}
int allocate_receive(mach_port_t *out) {
    return mach_port_allocate(mach_task_self(), MACH_PORT_RIGHT_RECEIVE, out);
}
}

extern "C" {
int mondrian_ofx_source_listen(const char *name, mach_port_t *listener) {
    return bootstrap_check_in(bootstrap_port, name, listener);
}

int mondrian_ofx_source_accept(mach_port_t listener, pid_t parent,
                               mach_msg_timeout_t timeout, unsigned int queue_limit, mach_port_t *out) {
    mach_port_t reply = MACH_PORT_NULL;
    auto status = receive_right(listener, parent, Hello, 0, timeout, &reply);
    if (status) {
        return status;
    }
    mach_port_t peer = MACH_PORT_NULL;
    status = allocate_receive(&peer);
    if (!status) {
        mach_port_limits_t limits{};
        limits.mpl_qlimit = queue_limit;
        status = mach_port_set_attributes(mach_task_self(), peer, MACH_PORT_LIMITS_INFO,
                    reinterpret_cast<mach_port_info_t>(&limits), MACH_PORT_LIMITS_INFO_COUNT);
    }
    if (!status) {
        status = send_right(reply, peer, MACH_MSG_TYPE_MAKE_SEND, Peer, 0, 0);
    }
    drop_send(reply);
    if (status) {
        drop_receive(peer);
        return status;
    }
    *out = peer;
    return 0;
}

int mondrian_ofx_source_connect_begin(const char *name, mach_port_t *out_reply) {
    mach_port_t listener = MACH_PORT_NULL;
    auto status = bootstrap_look_up(bootstrap_port, name, &listener);
    if (status) {
        return status;
    }
    mach_port_t reply = MACH_PORT_NULL;
    status = allocate_receive(&reply);
    if (!status) {
        status = send_right(listener, reply, MACH_MSG_TYPE_MAKE_SEND, Hello, 0, 0);
    }
    drop_send(listener);
    if (status) {
        drop_receive(reply);
        return status;
    }
    *out_reply = reply;
    return 0;
}

int mondrian_ofx_source_connect_poll(mach_port_t reply, pid_t child,
                                    mach_msg_timeout_t timeout, mach_port_t *out_peer) {
    *out_peer = MACH_PORT_NULL;
    auto status = receive_right(reply, child, Peer, 0, timeout, out_peer);
    if (status == MACH_RCV_TIMED_OUT || status == MACH_RCV_INTERRUPTED) {
        return 0;
    }
    return status;
}

void mondrian_ofx_source_drop_receive(mach_port_t receive) {
    drop_receive(receive);
}
void mondrian_ofx_source_drop_send(mach_port_t send) {
    drop_send(send);
}

int mondrian_ofx_source_send(mach_port_t peer, int fd, uint64_t ticket) {
    mach_port_t right = MACH_PORT_NULL;
    if (fileport_makeport(fd, &right) < 0) {
        return errno;
    }
    // The Rust owner publishes the control packet only after this succeeds.
    // A full queue is a protocol fault. Never block waiting for a slot.
    auto status = send_right(peer, right, MACH_MSG_TYPE_COPY_SEND, Source, ticket, 0);
    drop_send(right);
    return status;
}

int mondrian_ofx_source_receive(mach_port_t peer, pid_t parent, uint64_t ticket, int *out) {
    mach_port_t right = MACH_PORT_NULL;
    // Grants are queued before the TCP manifest. Missing or out-of-order
    // grants retire the render. Never block a native callback on Mach IPC.
    auto status = receive_right(peer, parent, Source, ticket, 0, &right);
    if (status) {
        return status;
    }
    const int fd = fileport_makefd(right);
    const int error = fd < 0 ? errno : 0;
    drop_send(right);
    if (!error) {
        *out = fd;
    }
    return error;
}

int mondrian_ofx_output_surface_send(mach_port_t peer, void *surface, uint64_t ticket) {
    if (!surface || !ticket) {
        return EINVAL;
    }
    const auto right = IOSurfaceCreateMachPort(static_cast<IOSurfaceRef>(surface));
    if (!MACH_PORT_VALID(right)) {
        return EINVAL;
    }
    // Publish the matching Render grant only once this bounded enqueue succeeds.
    const auto status = send_right(peer, right, MACH_MSG_TYPE_COPY_SEND, OutputSurface, ticket, 0);
    drop_send(right);
    return status;
}

int mondrian_ofx_output_surface_receive(mach_port_t peer, pid_t parent, uint64_t ticket, void **out) {
    if (!out || !ticket) {
        return EINVAL;
    }
    *out = nullptr;
    mach_port_t right = MACH_PORT_NULL;
    const auto status = receive_right(peer, parent, OutputSurface, ticket, 0, &right);
    if (status) {
        return status;
    }
    auto surface = IOSurfaceLookupFromMachPort(right);
    drop_send(right);
    if (!surface) {
        return EPROTO;
    }
    // Lookup transfers its own retain. The receiver adopts exactly that retain.
    *out = surface;
    return 0;
}
}
