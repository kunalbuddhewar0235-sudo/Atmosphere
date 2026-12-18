#pragma once

#include <cstddef>
#include <cstdint>
#include <string>

namespace peanuts::util {
namespace detail {

inline void appendJsonUnicodeEscape(std::string& output, uint16_t value) {
    static constexpr char hex[] = "0123456789abcdef";
    output += "\\u";
    output.push_back(hex[(value >> 12u) & 0x0Fu]);
    output.push_back(hex[(value >> 8u) & 0x0Fu]);
    output.push_back(hex[(value >> 4u) & 0x0Fu]);
    output.push_back(hex[value & 0x0Fu]);
}

// Decode one UTF-8 scalar. Invalid input consumes one byte and yields U+FFFD,
// ensuring malformed provider-supplied names cannot corrupt the JSON report.
inline uint32_t decodeUtf8Scalar(const std::string& input, size_t& offset) {
    const auto byte = [&](size_t index) {
        return static_cast<uint8_t>(static_cast<unsigned char>(input[index]));
    };
    const size_t remaining = input.size() - offset;
    const uint8_t lead = byte(offset);
    if (lead <= 0x7Fu) {
        ++offset;
        return lead;
    }

    size_t length = 0;
    uint32_t value = 0;
    uint32_t minimum = 0;
    if (lead >= 0xC2u && lead <= 0xDFu) {
        length = 2;
        value = lead & 0x1Fu;
        minimum = 0x80u;
    } else if (lead >= 0xE0u && lead <= 0xEFu) {
        length = 3;
        value = lead & 0x0Fu;
        minimum = 0x800u;
    } else if (lead >= 0xF0u && lead <= 0xF4u) {
        length = 4;
        value = lead & 0x07u;
        minimum = 0x10000u;
    } else {
        ++offset;
        return 0xFFFDu;
    }

    if (remaining < length) {
        ++offset;
        return 0xFFFDu;
    }
    for (size_t i = 1; i < length; ++i) {
        const uint8_t next = byte(offset + i);
        if ((next & 0xC0u) != 0x80u) {
            ++offset;
            return 0xFFFDu;
        }
        value = (value << 6u) | (next & 0x3Fu);
    }
    if (value < minimum || value > 0x10FFFFu ||
        (value >= 0xD800u && value <= 0xDFFFu)) {
        ++offset;
        return 0xFFFDu;
    }
    offset += length;
    return value;
}

} // namespace detail

// Returns an ASCII-only JSON string literal. Non-ASCII UTF-8 is decoded to
// Unicode scalar values before escaping, so e.g. UTF-8 C3 A9 becomes U+00E9,
// not the two mojibake characters U+00C3 U+00A9. ASCII output is intentional:
// JNI NewStringUTF consumes Modified UTF-8, not arbitrary four-byte UTF-8.
inline std::string jsonQuoteUtf8(const std::string& value) {
    std::string output;
    output.reserve(value.size() + 2u);
    output.push_back('"');

    for (size_t offset = 0; offset < value.size();) {
        const uint32_t scalar = detail::decodeUtf8Scalar(value, offset);
        switch (scalar) {
        case '"': output += "\\\""; continue;
        case '\\': output += "\\\\"; continue;
        case '\b': output += "\\b"; continue;
        case '\f': output += "\\f"; continue;
        case '\n': output += "\\n"; continue;
        case '\r': output += "\\r"; continue;
        case '\t': output += "\\t"; continue;
        default: break;
        }

        if (scalar < 0x20u) {
            detail::appendJsonUnicodeEscape(output, static_cast<uint16_t>(scalar));
        } else if (scalar < 0x7Fu) {
            output.push_back(static_cast<char>(scalar));
        } else if (scalar <= 0xFFFFu) {
            detail::appendJsonUnicodeEscape(output, static_cast<uint16_t>(scalar));
        } else {
            const uint32_t adjusted = scalar - 0x10000u;
            detail::appendJsonUnicodeEscape(
                output, static_cast<uint16_t>(0xD800u + (adjusted >> 10u)));
            detail::appendJsonUnicodeEscape(
                output, static_cast<uint16_t>(0xDC00u + (adjusted & 0x3FFu)));
        }
    }

    output.push_back('"');
    return output;
}

} // namespace peanuts::util
