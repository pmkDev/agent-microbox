#include <ctype.h>
#include <stddef.h>
#include <stdint.h>

/* The number of words in the first `length` bytes of `text`. */
size_t count_words(const uint8_t *text, size_t length) {
    size_t words = 0;
    int inside = 0;
    for (size_t i = 0; i < length; i++) {
        int space = isspace(text[i]);
        words += !space && !inside;
        inside = !space;
    }
    return words;
}
