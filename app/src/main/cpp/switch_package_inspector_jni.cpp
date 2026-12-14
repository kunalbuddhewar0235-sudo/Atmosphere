#include "switch_pfs0_file_source.h"
#include "switch_pfs0_reader.h"

#include <jni.h>
#include <algorithm>
#include <array>
#include <cstdint>
#include <sstream>
#include <string>

namespace {
const char* pfs0ErrorName(peanuts::content::Pfs0Error error) {
    using peanuts::content::Pfs0Error;
    switch (error) {
    case Pfs0Error::None: return "none";
    case Pfs0Error::SourceChanged: return "sourceChanged";
    case Pfs0Error::HeaderTooSmall: return "headerTooSmall";
    case Pfs0Error::HeaderReadFailed: return "headerReadFailed";
    case Pfs0Error::InvalidMagic: return "invalidMagic";
    case Pfs0Error::EntryCountOutOfRange: return "entryCountOutOfRange";
    case Pfs0Error::StringTableTooLarge: return "stringTableTooLarge";
    case Pfs0Error::MetadataOutOfBounds: return "metadataOutOfBounds";
    case Pfs0Error::EntryTableReadFailed: return "entryTableReadFailed";
    case Pfs0Error::StringTableReadFailed: return "stringTableReadFailed";
    case Pfs0Error::InvalidNameOffset: return "invalidNameOffset";
    case Pfs0Error::UnterminatedName: return "unterminatedName";
    case Pfs0Error::EmptyName: return "emptyName";
    case Pfs0Error::InvalidName: return "invalidName";
    case Pfs0Error::DuplicateName: return "duplicateName";
    case Pfs0Error::FileRangeOutOfBounds: return "fileRangeOutOfBounds";
    case Pfs0Error::OverlappingFileRanges: return "overlappingFileRanges";
    case Pfs0Error::EntryNotFound: return "entryNotFound";
    case Pfs0Error::FileTooLarge: return "fileTooLarge";
    case Pfs0Error::FileReadFailed: return "fileReadFailed";
    case Pfs0Error::AllocationFailure: return "allocationFailure";
    case Pfs0Error::InvalidChunkSize: return "invalidChunkSize";
    case Pfs0Error::InvalidVisitor: return "invalidVisitor";
    case Pfs0Error::VisitorRejected: return "visitorRejected";
    case Pfs0Error::VisitorException: return "visitorException";
    }
    return "unknown";
}

std::string jsonQuote(const std::string& value) {
    static constexpr char hex[] = "0123456789abcdef";
    std::string result;
    result.reserve(value.size() + 2u);
    result.push_back('"');
    for (const unsigned char ch : value) {
        if (ch == '"' || ch == '\\') {
            result.push_back('\\');
            result.push_back(static_cast<char>(ch));
        } else if (ch < 0x20u || ch >= 0x7Fu) {
            result += "\\u00";
            result.push_back(hex[(ch >> 4u) & 0x0Fu]);
            result.push_back(hex[ch & 0x0Fu]);
        } else {
            result.push_back(static_cast<char>(ch));
        }
    }
    result.push_back('"');
    return result;
}

jstring makeString(JNIEnv* env, const std::string& value) {
    return env->NewStringUTF(value.c_str());
}
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_inspectPfs0FileDescriptor(
    JNIEnv* env, jobject, jint fileDescriptor) {
    try {
        peanuts::content::FileDescriptorByteSource source(fileDescriptor);
        if (!source.isValid())
            return makeString(env,
                "{\"ok\":false,\"stage\":\"fdSource\",\"error\":\"invalidOrNonRegularFileDescriptor\"}");

        peanuts::content::Pfs0Archive archive;
        const auto parsed = archive.parse(source);
        if (!parsed.ok()) {
            std::ostringstream failure;
            failure << "{\"ok\":false,\"stage\":\"pfs0Parse\",\"error\":\""
                    << pfs0ErrorName(parsed.error) << "\",\"entryIndex\":"
                    << parsed.entryCount
                    << ",\"detail\":\"PFS0 metadata was not accepted. XCI/HFS0 parsing is a separate unsupported path.\"}";
            return makeString(env, failure.str());
        }

        constexpr size_t kMaximumReportedEntries = 24;
        std::ostringstream report;
        report << "{\"ok\":true,\"format\":\"PFS0\",\"entryCount\":"
               << archive.entries().size()
               << ",\"dataRegionOffset\":" << archive.dataRegionOffset()
               << ",\"dataRegionSize\":" << archive.dataRegionSize()
               << ",\"entries\":[";
        const size_t count = archive.entries().size() < kMaximumReportedEntries
            ? archive.entries().size() : kMaximumReportedEntries;
        for (size_t i = 0; i < count; ++i) {
            if (i != 0) report << ',';
            const auto& entry = archive.entries()[i];
            report << "{\"name\":" << jsonQuote(entry.name)
                   << ",\"offset\":" << entry.offset
                   << ",\"size\":" << entry.size << '}';
        }
        report << "],\"entriesTruncated\":"
               << (archive.entries().size() > count ? "true" : "false")
               << ",\"ncaCount\":";
        size_t ncaCount = 0;
        for (const auto& entry : archive.entries()) {
            if (entry.name.size() >= 4u &&
                entry.name.compare(entry.name.size() - 4u, 4u, ".nca") == 0)
                ++ncaCount;
        }
        report << ncaCount << '}';
        return makeString(env, report.str());
    } catch (...) {
        return makeString(env,
            "{\"ok\":false,\"stage\":\"pfs0JNI\",\"error\":\"nativeException\"}");
    }
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_readFirstNcaEntryPrefix(
    JNIEnv* env, jobject, jint fileDescriptor) {
    try {
        peanuts::content::FileDescriptorByteSource source(fileDescriptor);
        if (!source.isValid())
            return makeString(env,
                "{\"ok\":false,\"stage\":\"fdSource\",\"error\":\"invalidOrNonRegularFileDescriptor\"}");

        peanuts::content::Pfs0Archive archive;
        const auto parsed = archive.parse(source);
        if (!parsed.ok()) {
            std::ostringstream failure;
            failure << "{\"ok\":false,\"stage\":\"pfs0Parse\",\"error\":\""
                    << pfs0ErrorName(parsed.error) << "\"}";
            return makeString(env, failure.str());
        }

        const peanuts::content::Pfs0Entry* selected = nullptr;
        for (const auto& entry : archive.entries()) {
            if (entry.name.size() >= 4u &&
                entry.name.compare(entry.name.size() - 4u, 4u, ".nca") == 0 &&
                entry.size != 0) {
                selected = &entry;
                break;
            }
        }
        if (selected == nullptr)
            return makeString(env,
                "{\"ok\":false,\"stage\":\"ncaEntry\",\"error\":\"noNonEmptyNcaEntry\"}");

        // Read only the fixed NCA header prefix. Do not allocate based on the
        // entry's potentially multi-gigabyte size or attempt key-dependent
        // decryption here.
        constexpr size_t kNcaHeaderPrefixBytes = 0x400;
        std::array<uint8_t, kNcaHeaderPrefixBytes> prefix{};
        const size_t bytesToRead = static_cast<size_t>(
            std::min<uint64_t>(selected->size, prefix.size()));
        const uint64_t sourceSize = archive.parsedSourceSize();
        const uint64_t dataRegionOffset = archive.dataRegionOffset();
        if (dataRegionOffset > sourceSize ||
            selected->offset > sourceSize - dataRegionOffset)
            return makeString(env,
                "{\"ok\":false,\"stage\":\"ncaEntry\",\"error\":\"entryOffsetOutOfBounds\"}");
        const uint64_t absoluteOffset = dataRegionOffset + selected->offset;
        if (bytesToRead > sourceSize - absoluteOffset)
            return makeString(env,
                "{\"ok\":false,\"stage\":\"ncaEntry\",\"error\":\"entryPrefixOutOfBounds\"}");
        if (!source.readAt(absoluteOffset, prefix.data(), bytesToRead) ||
            source.size() != sourceSize)
            return makeString(env,
                "{\"ok\":false,\"stage\":\"ncaEntryRead\",\"error\":\"sourceChangedOrReadFailed\"}");

        // The NCA header body (including its magic field at 0x200) may be
        // AES-XTS encrypted. A non-matching raw magic is therefore not treated
        // as a malformed package and is never claimed to be a decrypted NCA.
        const auto hasMagic = [&prefix, bytesToRead](const char* magic) {
            return bytesToRead >= 0x204 &&
                prefix[0x200] == static_cast<uint8_t>(magic[0]) &&
                prefix[0x201] == static_cast<uint8_t>(magic[1]) &&
                prefix[0x202] == static_cast<uint8_t>(magic[2]) &&
                prefix[0x203] == static_cast<uint8_t>(magic[3]);
        };
        const char* visibleMagic = "notVisible";
        if (hasMagic("NCA0")) visibleMagic = "NCA0";
        else if (hasMagic("NCA1")) visibleMagic = "NCA1";
        else if (hasMagic("NCA2")) visibleMagic = "NCA2";
        else if (hasMagic("NCA3")) visibleMagic = "NCA3";

        std::ostringstream report;
        report << "{\"ok\":true,\"format\":\"PFS0\",\"entryName\":"
               << jsonQuote(selected->name)
               << ",\"entrySize\":" << selected->size
               << ",\"prefixBytesRead\":" << bytesToRead
               << ",\"visibleNcaMagic\":"
               << jsonQuote(visibleMagic)
               << ",\"note\":\"Raw NCA prefix read only; header decryption, integrity verification, ExeFS extraction and title launch are not implemented.\"}";
        return makeString(env, report.str());
    } catch (...) {
        return makeString(env,
            "{\"ok\":false,\"stage\":\"ncaPrefixJNI\",\"error\":\"nativeException\"}");
    }
}
