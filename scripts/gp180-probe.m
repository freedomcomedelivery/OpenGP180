// SPDX-License-Identifier: GPL-3.0-only
// clang -O2 -fobjc-arc -framework Foundation -framework CoreMIDI scripts/gp180-probe.m -o /tmp/gp180-probe
// MIDI 1.0 byte packets are intentional. Reports may span several callbacks.
#import <CoreMIDI/CoreMIDI.h>
#import <Foundation/Foundation.h>
#include <ctype.h>
#include <stdatomic.h>
#include <sys/file.h>
#include <unistd.h>

static const char help[] =
    "gp180-probe --list | --panel COUNT [interval-ms] | --watch NAME [seconds] | --query ID [count [interval-ms]] | --send HEX\n"
    "Example: --watch Chocolate 30, --query 41 10 100, --send C001, --send 'B0 30 7F'\n"
    "One 12-word JSON array per query. IDs 5/7/11/23 control audio probes, 39 resets LCD.\n";

static void check(OSStatus rc, const char *action) {
    if (rc) {
        fprintf(stderr, "%s failed (%d)\n", action, (int)rc);
        exit(1);
    }
}

static int number(const char *arg, int low, int high) {
    char *end;
    long value = strtol(arg, &end, 10);
    if (end == arg || *end || value < low || value > high) {
        fprintf(stderr, "Expected %d..%d, got %s\n", low, high, arg);
        exit(2);
    }
    return (int)value;
}

static NSString *name(MIDIEndpointRef ep) {
    CFStringRef s = NULL;
    if (MIDIObjectGetStringProperty(ep, kMIDIPropertyDisplayName, &s))
        MIDIObjectGetStringProperty(ep, kMIDIPropertyName, &s);
    return CFBridgingRelease(s) ?: @"";
}

// A nil filter only lists. Refuse ambiguity rather than opening the first match.
static MIDIEndpointRef findEndpoint(BOOL input, NSString *filter) {
    ItemCount count = input ? MIDIGetNumberOfSources() : MIDIGetNumberOfDestinations();
    MIDIEndpointRef found = 0;
    for (ItemCount i = 0; i < count; ++i) {
        MIDIEndpointRef ep = input ? MIDIGetSource(i) : MIDIGetDestination(i);
        SInt32 offline = 0;
        MIDIObjectGetIntegerProperty(ep, kMIDIPropertyOffline, &offline);
        if (!ep || offline) continue;
        NSString *label = name(ep);
        if (!filter) {
            printf("%s\t%s\n", input ? "source" : "destination", label.UTF8String);
            continue;
        }
        if ([label rangeOfString:filter options:NSCaseInsensitiveSearch].location == NSNotFound)
            continue;
        if (found) {
            fprintf(stderr, "Multiple matches for %s\n", filter.UTF8String);
            exit(1);
        }
        found = ep;
    }
    if (filter && !found) {
        fprintf(stderr, "Missing %s %s\n", filter.UTF8String, input ? "source" : "destination");
        exit(1);
    }
    return found;
}

static dispatch_semaphore_t reply;
static atomic_bool waiting;
static uint8_t header, frame[66];
static uint32_t words[12];
static size_t used;

static void received(uint8_t byte) {
    if (byte >= 0xf8) return; // MIDI Real-Time may interrupt SysEx
    if (byte == 0xf0) used = 0;
    else if (!used || used == sizeof(frame) || (byte >= 0x80 && byte != 0xf7)) {
        used = 0;
        return;
    }
    frame[used++] = byte;
    if (byte != 0xf7) return;
    const size_t size = used;
    used = 0;
    if (size != sizeof(frame) || memcmp(frame, "\xf0\x7d\x47\x50", 4) || frame[4] != header)
        return;
    uint32_t decoded[12] = {0};
    for (int i = 0; i < 12; ++i) {
        const uint8_t *data = &frame[5 + 5*i];
        if (data[4] > 15) return;
        for (int j = 0; j < 5; ++j) decoded[i] |= (uint32_t)data[j] << (7*j);
    }
    if (atomic_exchange(&waiting, false)) {
        memcpy(words, decoded, sizeof words);
        dispatch_semaphore_signal(reply);
    }
}

static void readPackets(const MIDIPacketList *list, void *ctx, void *source) {
    (void)ctx;
    (void)source;
    const MIDIPacket *p = list->packet;
    for (UInt32 i = 0; i < list->numPackets; ++i, p = MIDIPacketNext(p)) {
        if (!reply) {
            printf("%llu", (unsigned long long)p->timeStamp);
            for (int j = 0; j < p->length; ++j) printf(" %02X", p->data[j]);
            puts("");
            fflush(stdout);
        } else {
            for (int j = 0; j < p->length; ++j) received(p->data[j]);
        }
    }
}

static void sendPacket(MIDIPortRef port, MIDIEndpointRef dst, uint8_t *data, size_t size) {
    MIDIPacketList packets;
    if (!MIDIPacketListAdd(&packets, sizeof packets, MIDIPacketListInit(&packets), 0, size, data))
        exit(1);
    check(MIDISend(port, dst, &packets), "MIDISend");
}

static int parseHex(int argc, char **argv, uint8_t *data) {
    int digits = 0;
    for (int i = 2; i < argc; ++i) {
        for (const unsigned char *c = (const unsigned char *)argv[i]; *c; ++c) {
            if (isspace(*c)) continue;
            if (!isxdigit(*c) || digits >= 6) return 0;
            int x = isdigit(*c) ? *c - '0' : tolower(*c) - 'a' + 10;
            data[digits/2] = (data[digits/2] << 4) | x;
            ++digits;
        }
    }
    if ((data[1] | data[2]) & 0x80) return 0;
    if (digits == 4 && (data[0] & 0xf0) == 0xc0) return 2;
    if (digits == 6 && (data[0] & 0xf0) == 0xb0) return 3;
    return 0;
}

// Use the MIDI 1.0 APIs to keep SysEx fragments in the original wire format.
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
int main(int argc, char **argv) {
    @autoreleasepool {
        BOOL list = argc == 2 && !strcmp(argv[1], "--list");
        BOOL watch = argc >= 3 && argc <= 4 && !strcmp(argv[1], "--watch") && argv[2][0];
        BOOL panel = argc >= 3 && argc <= 4 && !strcmp(argv[1], "--panel");
        BOOL query = panel || (argc >= 3 && argc <= 5 && !strcmp(argv[1], "--query"));
        BOOL send = argc >= 3 && !strcmp(argv[1], "--send");
        uint8_t data[6] = {0};
        int length = send ? parseHex(argc, argv, data) : 0;
        int id = panel ? 41 : query ? number(argv[2], 1, 47) : 0;
        if ((!list && !watch && !query && !length) || (query && (!(id & 1) || id == 13))) {
            fputs(help, stderr);
            return 2;
        }
        int count = query && argc > 3 ? number(argv[3], 1, 1000000) : 1;
        int interval = query && argc > 4 ? number(argv[4], 0, 60000) : 100;
        if (panel) {
            count = number(argv[2], 1, 1000000);
            interval = argc > 3 ? number(argv[3], 1, 60000) : 50;
        }
        int seconds = watch && argc > 3 ? number(argv[3], 1, 86400) : 30;
        if (query) {
            header = id == 3 ? 4 : (id <= 7 || id == 11 || id == 23) ? 2 : 10;
            reply = dispatch_semaphore_create(0);
            memcpy(data, (uint8_t[]){0xf0, 0x7d, 0x47, 0x50, id, 0xf7}, 6);
            length = 6;
            // Detail queries share their response header. Serialize local probes.
            int lock = open(NSBundle.mainBundle.executablePath.fileSystemRepresentation, O_RDONLY);
            if (lock < 0 || flock(lock, LOCK_EX)) { perror("lock"); return 1; }
        }
        MIDIClientRef client;
        check(MIDIClientCreate(CFSTR("gp180-probe"), NULL, NULL, &client), "MIDIClientCreate");
        if (list) {
            findEndpoint(YES, nil);
            findEndpoint(NO, nil);
        }
        if (watch || query) {
            NSString *filter = watch ? [NSString stringWithUTF8String:argv[2]] : @"OpenGP180";
            MIDIEndpointRef src = findEndpoint(YES, filter);
            MIDIPortRef input;
            check(MIDIInputPortCreate(client, CFSTR("in"), readPackets, NULL, &input), "input");
            check(MIDIPortConnectSource(input, src, NULL), "connect");
            if (watch) sleep(seconds);
        }
        if (query || send) {
            MIDIEndpointRef dst = findEndpoint(NO, @"OpenGP180");
            MIDIPortRef output;
            check(MIDIOutputPortCreate(client, CFSTR("out"), &output), "output");
            for (int n = 0; n < count; ++n) {
                if (panel) {
                    // Read-only detail reports. Each response has the same header,
                    // so keep one request in flight for the duration of this client.
                    static const uint8_t ids[] = {41, 35, 43, 25, 45};
                    id = data[4] = ids[n % sizeof(ids)];
                }
                if (query) atomic_store(&waiting, true);
                sendPacket(output, dst, data, length);
                if (send) { usleep(20000); break; }
                if (dispatch_semaphore_wait(reply, dispatch_time(DISPATCH_TIME_NOW, 2*NSEC_PER_SEC))) {
                    fprintf(stderr, "No valid reply to query %d\n", id);
                    return 1;
                }
                if (panel) printf("%d ", id);
                printf("[");
                for (int i = 0; i < 12; ++i) printf("%s%u", i ? "," : "", words[i]);
                puts("]");
                fflush(stdout);
                if (n+1 < count) usleep(interval*1000);
            }
        }
        MIDIClientDispose(client);
        return 0;
    }
}
#pragma clang diagnostic pop
