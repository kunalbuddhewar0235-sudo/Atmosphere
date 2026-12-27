#include "switch_nca_header_crypto.h"

#include <algorithm>
#include <array>
#include <cassert>
#include <cstdint>
#include <cstring>
#include <iterator>
#include <limits>
#include <string>
#include <vector>

using namespace peanuts::content;

namespace {

int base64Value(char value) {
    if (value >= 'A' && value <= 'Z') return value - 'A';
    if (value >= 'a' && value <= 'z') return value - 'a' + 26;
    if (value >= '0' && value <= '9') return value - '0' + 52;
    if (value == '+') return 62;
    if (value == '/') return 63;
    return -1;
}

std::vector<uint8_t> decodeBase64(const char* text) {
    std::vector<uint8_t> output;
    uint32_t accumulator = 0;
    unsigned bits = 0;
    for (const char* p = text; *p != '\0'; ++p) {
        if (*p == '=' || *p == '\n' || *p == '\r' || *p == ' ' || *p == '\t')
            continue;
        const int value = base64Value(*p);
        assert(value >= 0);
        accumulator = (accumulator << 6u) | static_cast<uint32_t>(value);
        bits += 6;
        if (bits >= 8) {
            bits -= 8;
            output.push_back(static_cast<uint8_t>(accumulator >> bits));
            accumulator &= (1u << bits) - 1u;
        }
    }
    return output;
}

constexpr const char kHeaderKeyText[] =
    "# key fixture for XTS tests only\n"
    "header_key = 000102030405060708090a0b0c0d0e0f"
    "101112131415161718191a1b1c1d1e1f\n";

constexpr const char kNca3EncryptedBase64[] =
    "8HGitALBBeo3AkEz4k1u9iEujMAXXhtrMmV9VPFZ2vazbXpJPiPVohkb8cpi/85UQb+RrUvWOyyGfh9O97BrEnVnRSgMoVFnJkD0uBCNlmV9TCvhOqoSs9Qo"
    "gLldJgSprwpPnllNaOtad5qYzQsQNC2Sfu8BmheXGYQFV1Gl2TCDMaQsEF02VTpgsRr90cg6Trx2Sx+RuygxPT4o46VNc1Q/Fz2TybTLuhbYvKUwAJXQQSBX"
    "EYVR2a21FCpcO04KsS9IWMYIFl6ySJHo6BWjgVwGnM6UznXwGKAYVqAeCpUuHYAV+0bKgP0PsX8qnDSL5qhr46ICp97HbvBOfgRIPrnM0tvPeUPlkMfAPi4O"
    "0pewigmYT/n5yJwywP3Nj4FOjp1LOcG/CCsvGg+FLcP0j8AUsjAOdchdbOf07zxa+sv0m6LgAoiiPlcZbcNViCFXip5FKmh+t7U7NHfT7aTG/ru+xZ/HvvRs"
    "utOrvGtK76+a62uTW6Va/CdHrU/lPdz+13yqomKM4KpNg2cD0TSs4i2casD51lETwh4F1JkTumZQyjwaNGQKh2IY3lDwfPdD/4kCxFaufvjO4o7A4MXb3Nzh"
    "c93ou4D2nYSjikzVgBSRAKFEy+hE+f41UYZlSrUlso20EcSdTJa4RnBHH2B2XQSOAxeGY7T+ydm7BYNcUvf1B0bsh38Cd22N5tViJSQMR52nGfCbEwUoc1ny"
    "PDcoZNCWkSEwwPoDYEhSk+bmGYAM9nkx9gl/KPf/lxLPwfRBd3zso/Qn8VrOAowyLOYjh8qE5KUuHHKR7X6k3dOwEosPYUIQnZOyzqN+r6YNK969/0U4C94t"
    "2aHV/6wwc2+gFfPLp92MF1Kr+1PIgFABCt4pNUafpCkeY+dWLU38Dn2CLSRhcouiXcx7u1jQQWPQaZYkRmcPUKFsYQ/0NSRrVp2HcxENI0BoziJDufswRy3w"
    "tvF27FxRCCy8viBRpa2JptEbTTTAEHqcMipKBMglkBZy+wRqnYibo/e1IjhY1H9fxJ3wySBKN4qk++XJ20Tb+s1mxXiRFXhJ8KzIjrJXh6nF4zyQ3v9Seu7S"
    "4C78xo0+4xmP3sgfePusAmBS4PSCN6VlrJIiiS4pGl0TiCQXCUSJ+0YjB+B6u2L0lZtuptWYoUVlX2dShmpAMHCNPneMO3ekKc6NPJCxJKr32fUac1SvtJTl"
    "scITt32ty5FJGd/awDGoDUNFg9RSrYWP+O6FrV58xDVUKbptT4bMsK1x0wtvSleUBzTkQhj836YUpqM5dPDuEa21qE67ehiE3c4ZPFXaVjK81Qa7YzZD8uLo"
    "nvTL6Ont4xl1bXqZ2MiKna50DhD8wxpYp+xamEuDjuR3hYpPeBYPBm+rjGu+k8wYmYg7mUZksDPNCvfns5JfuJpp72pBhO8qDymOsrgpM7qdai//VA3mOhKL"
    "zpNw1dlG6gjKr069BtO6CSbF2HZV/+4r1/Qq4WrgoBv/giq9sMcsaXJZHgNcEjasdue9cAMlXThgdwY5NEaDi4AdgBsLbtmDU+ufNG6hzbV2Hzs0jMgeqUsf"
    "o3Uzss7WjW5ggEo3IAX6gfagfA7DxgNCOw6pJvQhmYFJGnLpQYUdi+A2p6UGUZrmtT+4rJ1d416r6nVbPyzcL212asKFEsUskCvpOfe1zMgte/c548J5Mf2I"
    "GBnGzE+UHCgiwc48GdEcPZyKV1FpaHYLS6VCnyJR9WuyNh0Q54eGDJwUkE8bZXwpQtNdyu98tFxEQ7imeR9qrL0BrwpGzmhvUQeVOXbmpUdV5AmCNUxylWS8"
    "ZSXw+p5ch8OEMOVtEaErclJ/rQ2HjOYdzhCqFEfYBARsd2TJsDBZh+nU6AUUvSxevzYC5OzSImihPzdnxBcaNpEsBsaq9avw20JFJJmfLqu8Vc6ggYjgbfE6"
    "HVDXOi4zGKYKJCPLwZRIc16a2F1TLem1ocCKCsuScP0pV2AjE5hP/tJ1gTUApfhy4GNblUZnrY07bQnscdeJtXhR6VloKsE/C76kToMXgi90bI+XInFnfE9j"
    "Rfmwt5qVIU7jU/M+X72sjCpZ3aMTsJCcNU+ab2BJdFS/GXs4X7i4H9LheTJL8hcTDYuq/b+c20Sd9mt4tKeKy4BOS0t9MBhYO+al/+ytSYp82ye5Xl203rvL"
    "V6U+qmgXklJEZ3wG7og7RMdLC67hUJzH8/dyP+ls9HVCgcs5PFGJa9xm8iFlUpKbAI340BNGfj3l42BgDKVt86hNRFi2WMCJx/kHJCfJeHMRu071H4czyJky"
    "S4PQb0EiGU4VdRTAiI0f3VWYZa37h3LzBO1fzPme0G1kbvdDR2UyhLhdzPaWZ6iuhLyb0+BKidiU/WgMUncoW+Fy/44++LpvYhcXO4NiPwGfzi7l5yXk8GRa"
    "XEunlaB5g+QYao58IOQd7sYEmtbkVN7K2T2io2loUEYRhKr7IqWom0QOEJuxjKF8TG3/lMMhkuJQpNplU3Qlg2+3ajenBkU++XQMyOZMx9iNXmqd4hYW8IN6"
    "dLTzo77HZEXsyJfrq+n5PMhaKZ08YIsd4dcQZPC5eexcV9MG5SP/p8oqtAFJhVB/fdRI3EPlnsjp9TCuzyHRC/DViqpAorILFdfNOTm3fhUhdE/sY9x13d5Q"
    "rd+nKI6rZQHmjAKIfmNi3150pxcdDd7ML2X2xPpuHQp5u4J358pKaxnsgQl9Yo6IsHWXZsiqGAOLZkETLJTmDIuZVYEV6ocA6I7e6y9ThNm7Ijr2H2uMs8p+"
    "6s0ji/al+CTk3qEk3vygZPkFfRggdxOW41YdJDH4Li9iavNrYN6Zc9UZ+fTFL7nneFFKKVPDMgB0ijX+y5ljSpxEeJ7yCpXGxZTfaGiLkMipubovZRg1ZZcl"
    "Ze+bc3QW/AVN4DE5Ub85CxrD7Z/L96lthq2R16V4N6rddh1W26KYbasxgxDWKmBGbavHKZeKZrCdh/YLt5yyEq3t0uLz107BeyyLyhcwa0VUKwx4WiHQObxp"
    "OcMwMyRGv8VxAfaMTMnzNRIUktQgmEakiP+h7T9Lx1P1WfqT4dBCa8PJNOdnyK9wnle2YXTo23zji3wxLPYLDYtdRDDqAjNbWu37ayqPRW1MoK2v19scM661"
    "0Q9zrahvZ5knwSu7AiNBIZ6aMGlSAmXaMpwsBkdSRj89RKxX0lNF325A0Mlh6NZsN1J1vRc6mMm4ylT69o+vg8PfpmQFPZatk3Woh+kEZLTbhM+lV12BPMM7"
    "1mzFah9+clADfgUbkxCvAtSN9gz09fYDEXKpcp3XqafMqHU9EZzPuHB4F6+owwj8VFnGz6vjt9WCLX4LY3z0y7ZZIdoz63fl5u+BH06G/65F8QxGbgm3SRzfp"
    "8GHWOj8bR6G/esMkGOU5NtgKoJTwpsTk6AhOyu4zovJsquGxdbA+CFxNtn6MqIMcNtCDkJcUKB3WqsXzptFDRGiUtHW9ADZsX51zdYKqY1gmJ+d+lX5NIG8I"
    "Seccw5Z6bsDW1wlWaibfKcKXgFbyCKcGxkOaDWIlm0XjaVN+UTejGDueQzg2UPa5bfsAjtuIY10nNzVtlb4o0iXzbe6zmbcIs1EObh75u2bRC8cTKKAbOJZ"
    "F3V50A2W9+nDWSXBMG3QVBVRKCqJyZCL3rQnfTCA2hU3JPRDRXZsehBezXWba9UruK7IsYhfFrQAUovUJokn1Y2KVcmG0mQhe/b8ujc0Bdxh8KRek9N3Xf7c"
    "tDKy/4FcvWY6AfOPcykAoNVTpWQ4wMBsa02QbMkknVhfVK6iZLQ02GttsIiVFTcxHgKpjFAhQrzEwOCWkm9WRhANq61KbCCs1VuwKtI1Yn1wt2nQSJm1cyRa"
    "K7n8HN9N0B1FpZQYUs1PZoVoBWP3F+dC5Uq4x/dTHUy6xuh8HwlwDjCLGzqyK2P2B9AqSsllvJ+3MTqV9xHp/yF60iTJ16iV+ejNX1mEWene2q8bUnhwnbtz"
    "1N2nLCpekc4bkYK449efdlqn+WIjzGb4R3Pn7V6IvTjAyNjtiXPg6Vx6hlvQ3yEU2HiQeGbI85cgyg3fYfuCjMhlLBKfj9SZ7OSu0GbJZ5UAyyZO+HVqJPdr"
    "KH1TjnpJ1Xs8rE3l";

std::array<uint8_t, 32> fixtureKey() {
    std::array<uint8_t, 32> key{};
    for (size_t i = 0; i < key.size(); ++i) key[i] = static_cast<uint8_t>(i);
    return key;
}

void testProdKeysHeaderKeyParsing() {
    const std::string valid =
        "# comment\nmaster_key_00 = ignored\n"
        "header_key = 000102030405060708090a0b0c0d0e0f"
        "101112131415161718191a1b1c1d1e1f\r\n";
    std::array<uint8_t, 32> output{};
    output.fill(0xA5);
    const auto parsed = NcaHeaderKeyParser::parseProdKeys(
        reinterpret_cast<const uint8_t*>(valid.data()), valid.size(),
        output.data(), output.size());
    assert(parsed.ok());
    for (size_t i = 0; i < output.size(); ++i)
        assert(output[i] == static_cast<uint8_t>(i));

    const std::string duplicate =
        "header_key = 000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f\n"
        "header_key = 000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f\n";
    output.fill(0xA5);
    assert(NcaHeaderKeyParser::parseProdKeys(
        reinterpret_cast<const uint8_t*>(duplicate.data()), duplicate.size(),
        output.data(), output.size()).error ==
        NcaHeaderKeyParseError::DuplicateHeaderKey);
    assert(std::all_of(output.begin(), output.end(), [](uint8_t b) { return b == 0; }));

    const std::string invalid = "header_key = 001122zz\n";
    output.fill(0xA5);
    assert(NcaHeaderKeyParser::parseProdKeys(
        reinterpret_cast<const uint8_t*>(invalid.data()), invalid.size(),
        output.data(), output.size()).error ==
        NcaHeaderKeyParseError::InvalidHeaderKeyHex);
    assert(std::all_of(output.begin(), output.end(), [](uint8_t b) { return b == 0; }));

    const std::string missing = "master_key_00 = 0000\n";
    assert(NcaHeaderKeyParser::parseProdKeys(
        reinterpret_cast<const uint8_t*>(missing.data()), missing.size(),
        output.data(), output.size()).error ==
        NcaHeaderKeyParseError::MissingHeaderKey);
    assert(NcaHeaderKeyParser::parseProdKeys(
        reinterpret_cast<const uint8_t*>(valid.data()),
        NcaHeaderKeyParser::kMaximumProdKeysBytes + 1u,
        output.data(), output.size()).error ==
        NcaHeaderKeyParseError::InputTooLarge);
}

void testNcaKeyAreaAccessKeyParsing() {
    const std::string valid =
        "master_key_03 = ignored\n"
        "key_area_key_application_03 = 000102030405060708090a0b0c0d0e0f\n"
        "key_area_key_ocean_03 = 101112131415161718191a1b1c1d1e1f\n"
        "KEY_AREA_KEY_SYSTEM_03 = 202122232425262728292a2b2c2d2e2f\n";
    std::array<uint8_t, 16> output{};
    for (uint8_t keyIndex = 0; keyIndex < 3; ++keyIndex) {
        output.fill(0xA5);
        const auto parsed = NcaKeyAreaKeyParser::parseProdKeys(
            reinterpret_cast<const uint8_t*>(valid.data()), valid.size(),
            keyIndex, 3, output.data(), output.size());
        assert(parsed.ok());
        for (size_t i = 0; i < output.size(); ++i)
            assert(output[i] == static_cast<uint8_t>(keyIndex * 0x10u + i));
    }

    const std::string duplicate =
        "key_area_key_application_03 = 000102030405060708090a0b0c0d0e0f\n"
        "key_area_key_application_03 = 000102030405060708090a0b0c0d0e0f\n";
    output.fill(0xA5);
    assert(NcaKeyAreaKeyParser::parseProdKeys(
        reinterpret_cast<const uint8_t*>(duplicate.data()), duplicate.size(),
        0, 3, output.data(), output.size()).error ==
        NcaKeyAreaKeyParseError::DuplicateKey);
    assert(std::all_of(output.begin(), output.end(), [](uint8_t b) { return b == 0; }));

    const std::string invalidHex =
        "key_area_key_application_03 = 001122zz445566778899aabbccddeeff\n";
    output.fill(0xA5);
    assert(NcaKeyAreaKeyParser::parseProdKeys(
        reinterpret_cast<const uint8_t*>(invalidHex.data()), invalidHex.size(),
        0, 3, output.data(), output.size()).error ==
        NcaKeyAreaKeyParseError::InvalidKeyHex);
    assert(std::all_of(output.begin(), output.end(), [](uint8_t b) { return b == 0; }));

    output.fill(0xA5);
    assert(NcaKeyAreaKeyParser::parseProdKeys(
        reinterpret_cast<const uint8_t*>(valid.data()), valid.size(),
        0, 4, output.data(), output.size()).error ==
        NcaKeyAreaKeyParseError::MissingKey);

    output.fill(0xA5);
    assert(NcaKeyAreaKeyParser::parseProdKeys(
        reinterpret_cast<const uint8_t*>(valid.data()), valid.size(),
        3, 3, output.data(), output.size()).error ==
        NcaKeyAreaKeyParseError::InvalidKeyIndex);
    assert(std::all_of(output.begin(), output.end(), [](uint8_t b) { return b == 0; }));

    output.fill(0xA5);
    assert(NcaKeyAreaKeyParser::parseProdKeys(
        reinterpret_cast<const uint8_t*>(valid.data()), valid.size(),
        0, 32, output.data(), output.size()).error ==
        NcaKeyAreaKeyParseError::UnsupportedKeyGeneration);
    assert(std::all_of(output.begin(), output.end(), [](uint8_t b) { return b == 0; }));

    assert(NcaKeyAreaKeyParser::parseProdKeys(
        reinterpret_cast<const uint8_t*>(valid.data()),
        NcaKeyAreaKeyParser::kMaximumProdKeysBytes + 1u,
        0, 3, output.data(), output.size()).error ==
        NcaKeyAreaKeyParseError::InputTooLarge);
}

void testNcaAesCtrKeyAreaUnwrapKnownAnswer() {
    // OpenSSL AES-128-ECB reference for Atmosphere's two-stage
    // GenerateAesKey operation. Access key 00..0f unwraps the fixed
    // KeyGenerationSource, then the derived key unwraps the NCA CTR slot.
    constexpr uint8_t key[16] = {
        0x00,0x01,0x02,0x03,0x04,0x05,0x06,0x07,
        0x08,0x09,0x0a,0x0b,0x0c,0x0d,0x0e,0x0f
    };
    constexpr uint8_t ciphertext[16] = {
        0xf0,0x82,0x7b,0x20,0x5a,0xe9,0xcc,0xf0,
        0x1b,0x82,0xca,0xdd,0xf2,0x18,0x69,0x48
    };
    constexpr uint8_t expected[16] = {
        0x00,0x11,0x22,0x33,0x44,0x55,0x66,0x77,
        0x88,0x99,0xaa,0xbb,0xcc,0xdd,0xee,0xff
    };
    std::array<uint8_t, NcaKeyAreaDecryptor::kEncryptedKeyAreaSize> encryptedArea{};
    std::memcpy(
        encryptedArea.data() + NcaKeyAreaDecryptor::kAesCtrKeyOffset,
        ciphertext, sizeof(ciphertext));
    std::array<uint8_t, 16> output{};
    output.fill(0xA5);
    const auto result = NcaKeyAreaDecryptor::decryptAesCtrKey(
        encryptedArea.data(), encryptedArea.size(),
        key, sizeof(key), output.data(), output.size());
    assert(result.ok());
    assert(std::equal(output.begin(), output.end(), expected));

    output.fill(0xA5);
    assert(NcaKeyAreaDecryptor::decryptAesCtrKey(
        encryptedArea.data(), encryptedArea.size() - 1u,
        key, sizeof(key), output.data(), output.size()).error ==
        NcaKeyAreaDecryptError::EncryptedKeyAreaTooSmall);
    assert(std::all_of(output.begin(), output.end(), [](uint8_t b) { return b == 0; }));

    output.fill(0xA5);
    assert(NcaKeyAreaDecryptor::decryptAesCtrKey(
        encryptedArea.data(), encryptedArea.size(),
        key, sizeof(key) - 1u, output.data(), output.size()).error ==
        NcaKeyAreaDecryptError::InvalidKeySize);
    assert(std::all_of(output.begin(), output.end(), [](uint8_t b) { return b == 0; }));
}

void testNcaAesCtrSectionRandomAccessKnownAnswer() {
    constexpr uint8_t key[16] = {
        0x00,0x01,0x02,0x03,0x04,0x05,0x06,0x07,
        0x08,0x09,0x0a,0x0b,0x0c,0x0d,0x0e,0x0f
    };
    constexpr uint64_t upperIv = 0x0102030405060708ull;
    constexpr uint8_t plaintext[64] = {
        0x07,0x14,0x21,0x2e,0x3b,0x48,0x55,0x62,
        0x6f,0x7c,0x89,0x96,0xa3,0xb0,0xbd,0xca,
        0xd7,0xe4,0xf1,0xfe,0x0b,0x18,0x25,0x32,
        0x3f,0x4c,0x59,0x66,0x73,0x80,0x8d,0x9a,
        0xa7,0xb4,0xc1,0xce,0xdb,0xe8,0xf5,0x02,
        0x0f,0x1c,0x29,0x36,0x43,0x50,0x5d,0x6a,
        0x77,0x84,0x91,0x9e,0xab,0xb8,0xc5,0xd2,
        0xdf,0xec,0xf9,0x06,0x13,0x20,0x2d,0x3a
    };
    constexpr uint8_t ciphertext[64] = {
        0x1f,0xae,0x48,0x95,0x7d,0x29,0xab,0x87,
        0xc8,0xb0,0x17,0x57,0x04,0x81,0x5f,0xb2,
        0x18,0x75,0x5c,0x60,0xd6,0xe1,0xeb,0x56,
        0x64,0x1d,0x07,0x45,0xf1,0x51,0x45,0x56,
        0xc7,0xb6,0xa9,0x2c,0xad,0x4d,0xe8,0x05,
        0x26,0x18,0x87,0x7c,0x45,0x17,0x4f,0xde,
        0x13,0xb7,0xf8,0x73,0x5e,0x8c,0xdd,0x4a,
        0x73,0x9c,0xfe,0x2d,0xb2,0x2c,0x7a,0xa5
    };

    std::array<uint8_t, 64> whole{};
    std::copy(std::begin(ciphertext), std::end(ciphertext), whole.begin());
    const auto wholeResult = NcaAesCtrSectionDecryptor::decryptAtOffset(
        whole.data(), whole.size(), key, sizeof(key), upperIv, 0);
    assert(wholeResult.ok());
    assert(std::equal(whole.begin(), whole.end(), std::begin(plaintext)));

    // Starts five bytes into counter block 2, exercising byte-granular
    // random-access reads across a block boundary without decrypting prefix.
    std::array<uint8_t, 23> partial{};
    std::copy(ciphertext + 0x25, ciphertext + 0x25 + partial.size(), partial.begin());
    const auto partialResult = NcaAesCtrSectionDecryptor::decryptAtOffset(
        partial.data(), partial.size(), key, sizeof(key), upperIv, 0x25);
    assert(partialResult.ok());
    assert(std::equal(partial.begin(), partial.end(), plaintext + 0x25));

    assert(NcaAesCtrSectionDecryptor::decryptAtOffset(
        partial.data(), partial.size(), key, sizeof(key) - 1u,
        upperIv, 0x25).error == NcaAesCtrDecryptError::InvalidKeySize);
    assert(NcaAesCtrSectionDecryptor::decryptAtOffset(
        partial.data(), partial.size(), key, sizeof(key),
        upperIv, static_cast<uint64_t>(std::numeric_limits<int64_t>::max())).error ==
        NcaAesCtrDecryptError::OffsetOutOfRange);
}

void testNcaAesCtrSectionAbsoluteNcaOffsetOpenSslKnownAnswer() {
    constexpr uint8_t key[16] = {
        0x00,0x01,0x02,0x03,0x04,0x05,0x06,0x07,
        0x08,0x09,0x0a,0x0b,0x0c,0x0d,0x0e,0x0f
    };
    constexpr uint64_t upperIv = 0x5566778811223344ull;
    constexpr uint64_t absoluteNcaOffset = 0xC00;
    constexpr uint8_t plaintext[64] = {
        0x0b,0x30,0x55,0x7a,0x9f,0xc4,0xe9,0x0e,
        0x33,0x58,0x7d,0xa2,0xc7,0xec,0x11,0x36,
        0x5b,0x80,0xa5,0xca,0xef,0x14,0x39,0x5e,
        0x83,0xa8,0xcd,0xf2,0x17,0x3c,0x61,0x86,
        0xab,0xd0,0xf5,0x1a,0x3f,0x64,0x89,0xae,
        0xd3,0xf8,0x1d,0x42,0x67,0x8c,0xb1,0xd6,
        0xfb,0x20,0x45,0x6a,0x8f,0xb4,0xd9,0xfe,
        0x23,0x48,0x6d,0x92,0xb7,0xdc,0x01,0x26
    };
    // OpenSSL EVP AES-128-CTR vector: IV = BE64(upperIv) ||
    // BE64(absoluteNcaOffset / 16), with the section starting at 0xC00.
    constexpr uint8_t ciphertext[64] = {
        0xbc,0xf3,0x81,0xd0,0xa6,0x78,0x2b,0xf4,
        0x37,0x2b,0x46,0x82,0x80,0xbf,0x75,0x24,
        0x36,0xb4,0x14,0x63,0x3e,0x48,0x27,0x93,
        0x30,0xf7,0x83,0xb4,0x18,0x10,0xdd,0x94,
        0x3b,0x28,0xb7,0x4c,0x3f,0x9e,0x5d,0x67,
        0x17,0x8b,0xbb,0x3d,0xa9,0xec,0x9e,0x7e,
        0xbb,0xec,0xbe,0xcf,0x10,0x1d,0xb5,0xdd,
        0x57,0x82,0x64,0x83,0xb2,0xac,0x04,0xd3
    };

    std::array<uint8_t, 64> whole{};
    std::copy(std::begin(ciphertext), std::end(ciphertext), whole.begin());
    const auto result = NcaAesCtrSectionDecryptor::decryptAtOffset(
        whole.data(), whole.size(), key, sizeof(key), upperIv, absoluteNcaOffset);
    assert(result.ok());
    assert(std::equal(whole.begin(), whole.end(), std::begin(plaintext)));

    std::array<uint8_t, 24> partial{};
    std::copy(ciphertext + 7, ciphertext + 31, partial.begin());
    const auto partialResult = NcaAesCtrSectionDecryptor::decryptAtOffset(
        partial.data(), partial.size(), key, sizeof(key), upperIv,
        absoluteNcaOffset + 7);
    assert(partialResult.ok());
    assert(std::equal(partial.begin(), partial.end(), plaintext + 7));
}

void testNca3HeaderRegionXtsDecryption() {
    const auto encrypted = decodeBase64(kNca3EncryptedBase64);
    assert(encrypted.size() == NcaHeaderXtsDecryptor::kEncryptedHeaderRegionSize);
    const auto key = fixtureKey();
    std::array<uint8_t, NcaHeaderXtsDecryptor::kEncryptedHeaderRegionSize> plaintext{};
    plaintext.fill(0xA5);
    NcaMainHeaderMetadata metadata{};
    const auto result = NcaHeaderXtsDecryptor::decryptEncryptedRegion(
        encrypted.data(), encrypted.size(), key.data(), key.size(),
        0x40000, plaintext.data(), plaintext.size(), metadata);
    assert(result.ok());
    assert(result.formatVersion == 3);
    assert(result.bytesDecrypted == plaintext.size());
    assert(result.sectionHeaderHashesVerified == metadata.sectionCount);
    assert(result.sectionHeaderHashMismatchIndex == 0xFF);
    assert(metadata.formatVersion == 3);
    assert(metadata.distributionType == 0);
    assert(metadata.contentType == 0);
    assert(metadata.keyGeneration == 2);
    assert(metadata.keyGeneration2 == 3);
    assert(metadata.properKeyGeneration == 3);
    assert(metadata.keyIndex == 0);
    assert(metadata.contentSize == 0x40000);
    assert(metadata.programId == 0x0100000000001000ull);
    assert(metadata.contentIndex == 7);
    assert(metadata.sdkAddonVersion == 0x12345678u);
    for (size_t i = 0; i < metadata.rightsId.size(); ++i)
        assert(metadata.rightsId[i] == static_cast<uint8_t>(i));
    for (size_t section = 0; section < 4; ++section) {
        const size_t offset = 0x400u + section * 0x200u;
        assert(plaintext[offset] == 2 && plaintext[offset + 1] == 0);
        assert(plaintext[offset + 2] == 1);
        assert(plaintext[offset + 3] == 2);
        assert(plaintext[offset + 4] == 3);
        for (size_t i = 8; i < 0x20; ++i)
            assert(plaintext[offset + i] == static_cast<uint8_t>(section + 1u));
    }
}

void testSectionHeaderHashVerifierKnownDigestAndMismatch() {
    std::array<uint8_t, NcaSectionHeaderHashVerifier::kRegionSize> region{};
    NcaMainHeaderMetadata metadata{};
    metadata.fileSystems[0].startSector = 6;
    metadata.fileSystems[0].endSector = 16;

    // Fixed 0..255 repeating FsHeader data. Its known SHA-256 digest was
    // generated independently and guards the verifier's offsets and length.
    for (size_t i = 0; i < NcaSectionHeaderHashVerifier::kFsHeaderSize; ++i)
        region[NcaSectionHeaderHashVerifier::kFsHeaderOffset + i] =
            static_cast<uint8_t>(i & 0xFFu);
    constexpr uint8_t expectedHash[32] = {
        0x11,0x00,0x09,0xdc,0xee,0x21,0x62,0x0b,
        0x16,0x6f,0x3a,0xbf,0xec,0xb5,0xef,0xf7,
        0xa8,0x73,0xbe,0x72,0x9d,0x1c,0x2d,0x53,
        0x82,0x2e,0x7a,0xcc,0x5f,0x34,0xeb,0x9b
    };
    std::memcpy(region.data() + NcaSectionHeaderHashVerifier::kFsHeaderHashOffset,
                expectedHash, sizeof(expectedHash));

    auto result = NcaSectionHeaderHashVerifier::verify(
        region.data(), region.size(), metadata);
    assert(result.ok());
    assert(result.verifiedCount == 1);
    assert(result.mismatchIndex == 0xFF);

    // Change one byte in the active header while preserving its stored digest.
    region[NcaSectionHeaderHashVerifier::kFsHeaderOffset + 7u] ^= 0x01u;
    result = NcaSectionHeaderHashVerifier::verify(
        region.data(), region.size(), metadata);
    assert(!result.ok());
    assert(result.error == NcaSectionHeaderHashError::Mismatch);
    assert(result.mismatchIndex == 0);
    assert(result.verifiedCount == 0);

    // Absent FsInfo slots are skipped, matching the production reader's
    // per-present-filesystem behavior.
    NcaMainHeaderMetadata emptyMetadata{};
    result = NcaSectionHeaderHashVerifier::verify(
        region.data(), region.size(), emptyMetadata);
    assert(result.ok());
    assert(result.verifiedCount == 0);

    assert(NcaSectionHeaderHashVerifier::verify(
        nullptr, region.size(), metadata).error ==
        NcaSectionHeaderHashError::InvalidInput);
    assert(NcaSectionHeaderHashVerifier::verify(
        region.data(), region.size() - 1u, metadata).error ==
        NcaSectionHeaderHashError::HeaderRegionTooSmall);
}

void testWrongKeyAndShortInputsAreTransactional() {
    const auto encrypted = decodeBase64(kNca3EncryptedBase64);
    auto key = fixtureKey();
    key[0] ^= 0x80;
    std::array<uint8_t, NcaHeaderXtsDecryptor::kEncryptedHeaderRegionSize> output{};
    output.fill(0xD7);
    NcaMainHeaderMetadata metadata{};
    metadata.programId = 0xAABBCCDDEEFF0011ull;
    const auto wrongKey = NcaHeaderXtsDecryptor::decryptEncryptedRegion(
        encrypted.data(), encrypted.size(), key.data(), key.size(),
        0x40000, output.data(), output.size(), metadata);
    assert(!wrongKey.ok());
    assert(wrongKey.error == NcaHeaderDecryptError::UnsupportedNcaVersion);
    assert(std::all_of(output.begin(), output.end(), [](uint8_t b) { return b == 0xD7; }));
    assert(metadata.programId == 0xAABBCCDDEEFF0011ull);

    const auto shortRegion = NcaHeaderXtsDecryptor::decryptEncryptedRegion(
        encrypted.data(), encrypted.size() - 1u, fixtureKey().data(), key.size(),
        0x40000, output.data(), output.size(), metadata);
    assert(shortRegion.error == NcaHeaderDecryptError::HeaderRegionTooSmall);
    assert(std::all_of(output.begin(), output.end(), [](uint8_t b) { return b == 0xD7; }));

    const auto shortEntry = NcaHeaderXtsDecryptor::decryptEncryptedRegion(
        encrypted.data(), encrypted.size(), fixtureKey().data(), key.size(),
        0xBFF, output.data(), output.size(), metadata);
    assert(shortEntry.error == NcaHeaderDecryptError::EntryTooSmall);
    assert(std::all_of(output.begin(), output.end(), [](uint8_t b) { return b == 0xD7; }));
}

} // namespace

int main() {
    testProdKeysHeaderKeyParsing();
    testNcaKeyAreaAccessKeyParsing();
    testNcaAesCtrKeyAreaUnwrapKnownAnswer();
    testNcaAesCtrSectionRandomAccessKnownAnswer();
    testNcaAesCtrSectionAbsoluteNcaOffsetOpenSslKnownAnswer();
    testNca3HeaderRegionXtsDecryption();
    testSectionHeaderHashVerifierKnownDigestAndMismatch();
    testWrongKeyAndShortInputsAreTransactional();
    return 0;
}
