// Access the built-in Simplified Pinyin source on a disposable macOS desktop.
#include <Carbon/Carbon.h>
#include <stdio.h>

int main(int argc, char **argv) {
    if (argc == 2) {
        CFStringRef name = CFStringCreateWithCString(NULL, argv[1], kCFStringEncodingUTF8);
        CFArrayRef list = TISCreateInputSourceList(NULL, true);
        int status = 1;
        for (CFIndex i = 0; i < CFArrayGetCount(list); ++i) {
            TISInputSourceRef source = (TISInputSourceRef)CFArrayGetValueAtIndex(list, i);
            CFStringRef id = TISGetInputSourceProperty(source, kTISPropertyInputSourceID);
            if (id && CFEqual(name, id)) {
                TISEnableInputSource(source);
                status = TISSelectInputSource(source) == noErr ? 0 : 1;
                break;
            }
        }
        CFRelease(list);
        CFRelease(name);
        return status;
    }
    TISInputSourceRef source = TISCopyCurrentKeyboardInputSource();
    if (!source) return 1;
    CFStringRef id = TISGetInputSourceProperty(source, kTISPropertyInputSourceID);
    char text[256];
    if (!id || !CFStringGetCString(id, text, sizeof(text), kCFStringEncodingUTF8)) return 1;
    puts(text);
    CFRelease(source);
    return 0;
}
