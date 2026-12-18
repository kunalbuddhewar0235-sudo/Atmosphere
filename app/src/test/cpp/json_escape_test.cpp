#include "json_escape.h"

#include <cassert>
#include <string>

int main() {
    using peanuts::util::jsonQuoteUtf8;

    assert(jsonQuoteUtf8("plain ASCII") == "\"plain ASCII\"");
    assert(jsonQuoteUtf8(R"INPUT(quote " and slash \)INPUT") ==
           R"JSON("quote \" and slash \\")JSON");
    assert(jsonQuoteUtf8(std::string("caf\xC3\xA9", 5)) ==
           "\"caf\\u00e9\"");
    assert(jsonQuoteUtf8(std::string("pad \xF0\x9F\x8E\xAE", 8)) ==
           "\"pad \\ud83c\\udfae\"");
    assert(jsonQuoteUtf8(std::string("a\0b", 3)) ==
           "\"a\\u0000b\"");
    assert(jsonQuoteUtf8(std::string("\xC3x", 2)) ==
           "\"\\ufffdx\"");
    assert(jsonQuoteUtf8(std::string("\xC0\xAF", 2)) ==
           "\"\\ufffd\\ufffd\"");
    assert(jsonQuoteUtf8(std::string("\xE2\x82", 2)) ==
           "\"\\ufffd\\ufffd\"");

    return 0;
}
