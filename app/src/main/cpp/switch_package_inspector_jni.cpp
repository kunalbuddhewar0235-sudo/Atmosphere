#include "switch_pfs0_file_source.h"
#include "switch_pfs0_reader.h"

#include <jni.h>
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
