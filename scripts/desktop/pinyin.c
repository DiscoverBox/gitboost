// Select the system keyboard in a disposable macOS GUI session.
#include <Carbon/Carbon.h>
#include <stdio.h>

static int current(void) {
    TISInputSourceRef source = TISCopyCurrentKeyboardInputSource();
    if (!source) return 1;
    CFStringRef identifier = TISGetInputSourceProperty(source, kTISPropertyInputSourceID);
    char text[256];
    if (!identifier || !CFStringGetCString(identifier, text, sizeof(text), kCFStringEncodingUTF8)) return 1;
    puts(text);
    CFRelease(source);
    return 0;
}

static OSStatus activate(CFStringRef name, Boolean selectMode) {
    CFArrayRef list = TISCreateInputSourceList(NULL, true);
    if (!list) return paramErr;
    OSStatus status = paramErr;
    for (CFIndex i = 0; i < CFArrayGetCount(list); ++i) {
        TISInputSourceRef source = (TISInputSourceRef)CFArrayGetValueAtIndex(list, i);
        CFStringRef identifier = TISGetInputSourceProperty(source, kTISPropertyInputSourceID);
        if (identifier && CFStringHasPrefix(identifier, CFSTR("com.apple.inputmethod.SCIM"))) {
            CFShow(identifier);
        }
        if (!identifier || !CFEqual(identifier, name)) continue;
        Boolean enabled = TISGetInputSourceProperty(source, kTISPropertyInputSourceIsEnabled) == kCFBooleanTrue;
        OSStatus enable = enabled ? noErr : TISEnableInputSource(source);
        status = selectMode ? TISSelectInputSource(source) : enable;
        fprintf(stderr, "TIS enabled=%d enable=%d status=%d\n", enabled, (int)enable, (int)status);
        break;
    }
    CFRelease(list);
    return status;
}

int main(int argc, char **argv) {
    if (argc == 1) return current();
    CFStringRef name = CFStringCreateWithCString(NULL, argv[1], kCFStringEncodingUTF8);
    // On a newly provisioned account the input method itself may be disabled.
    // Enable its parent, then look up the input mode again after registration.
    if (CFEqual(name, CFSTR("com.apple.inputmethod.SCIM.ITABC"))) {
        activate(CFSTR("com.apple.inputmethod.SCIM"), false);
        CFRunLoopRunInMode(kCFRunLoopDefaultMode, .6, false);
    }
    OSStatus result = activate(name, true);
    CFRunLoopRunInMode(kCFRunLoopDefaultMode, .6, false);
    if (result != noErr) result = activate(name, true);
    CFRelease(name);
    current();
    return result != noErr;
}
