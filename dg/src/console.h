#pragma once
#define WIN32_LEAN_AND_MEAN
#include <windows.h>

static inline int console_wait(int limit_ms) {
    return WaitForSingleObject(GetStdHandle(STD_INPUT_HANDLE), (DWORD)limit_ms) != WAIT_FAILED;
}

static inline int console_mouse(int on) {
    HANDLE input = GetStdHandle(STD_INPUT_HANDLE);
    DWORD mode = 0;
    if (!GetConsoleMode(input, &mode)) return 0;
    mode &= ~(DWORD)(ENABLE_MOUSE_INPUT | ENABLE_QUICK_EDIT_MODE);
    return SetConsoleMode(input, mode | ENABLE_EXTENDED_FLAGS | (on ? ENABLE_MOUSE_INPUT : ENABLE_QUICK_EDIT_MODE)) != 0;
}

static inline int console_read(unsigned int *words, int records) {
    HANDLE input = GetStdHandle(STD_INPUT_HANDLE);
    DWORD count = 0;
    _Static_assert(sizeof(INPUT_RECORD) == 20, "five words per record");
    if (!GetNumberOfConsoleInputEvents(input, &count)) return -1;
    if (count == 0) return 0;
    return ReadConsoleInputW(input, (INPUT_RECORD *)words, (DWORD)records, &count) ? (int)count : -1;
}
