#include "switch_pfs0_file_source.h"
#include "switch_pfs0_reader.h"
#include "switch_nca_header_region.h"
#include "switch_nca_header_crypto.h"
#include "switch_nca_header_signature.h"
#include "switch_nca_section_integrity.h"
#include "switch_nca_meta_reader.h"
#include "switch_xci_reader.h"
#include "switch_package_nca_source.h"
#include "switch_cnmt_package_catalog_verifier.h"
#include "switch_cnmt_content_verifier.h"
#include "json_escape.h"
#include "peanuts_rust_core_ffi.h"
#include <unistd.h>
#include <vapours/crypto/crypto_sha256_generator.hpp>

#include <jni.h>
#include <algorithm>
#include <array>
#include <cstdint>
#include <limits>
#include <sstream>
#include <string>
#include <vector>

namespace {
using peanuts::util::jsonQuoteUtf8;

constexpr uint64_t kUnknownAssetRangeLength = std::numeric_limits<uint64_t>::max();

bool validAssetRange(jlong startOffset, jlong rangeLength) {
    return startOffset >= 0 && rangeLength >= -1;
}

uint64_t assetRangeLength(jlong rangeLength) {
    return rangeLength < 0 ? kUnknownAssetRangeLength
                           : static_cast<uint64_t>(rangeLength);
}

constexpr std::size_t kRustNcaHeaderKeyBytes = 32u;
constexpr std::size_t kRustKeyAreaKeyBytes = 16u;

const char* rustHeaderKeyErrorName(std::int32_t status) {
    switch (status) {
    case 0: return "none";
    case 1: return "invalidInput";
    case 2: return "fileTooLarge";
    case 3: return "headerKeyMissing";
    case 4: return "duplicateHeaderKey";
    case 5: return "invalidHeaderKeyHex";
    default: return "unknown";
    }
}

const char* rustKeyAreaKeyErrorName(std::int32_t status) {
    switch (status) {
    case 0: return "available";
    case 1: return "invalidProdKeysInput";
    case 2: return "prodKeysTooLarge";
    case 3: return "invalidKeyIndex";
    case 4: return "unsupportedKeyGeneration";
    case 5: return "keyAreaAccessKeyMissing";
    case 6: return "duplicateKeyAreaAccessKey";
    case 7: return "invalidKeyAreaAccessKeyHex";
    default: return "unknown";
    }
}

const char* cnmtPackageCatalogErrorName(
    peanuts::content::CnmtPackageCatalogError error) {
    using Error = peanuts::content::CnmtPackageCatalogError;
    switch (error) {
    case Error::None: return "verified";
    case Error::InvalidInput: return "invalidInput";
    case Error::InvalidRecordSize: return "invalidContentRecordSize";
    case Error::DuplicateContentRecord: return "duplicateCnmtContentId";
    case Error::ContentNotFound: return "contentNotFound";
    case Error::DuplicatePackageEntry: return "duplicatePackageEntry";
    case Error::ContentSizeMismatch: return "contentSizeMismatch";
    case Error::AllocationFailure: return "allocationFailure";
    }
    return "unknown";
}

const char* cnmtContentVerificationErrorName(
    peanuts::content::CnmtContentVerificationError error) {
    using Error = peanuts::content::CnmtContentVerificationError;
    switch (error) {
    case Error::None: return "verified";
    case Error::InvalidRecordSize: return "invalidRecordSize";
    case Error::WrongArchiveSource: return "wrongArchiveSource";
    case Error::ArchiveChanged: return "archiveChanged";
    case Error::SourceChanged: return "sourceChanged";
    case Error::ContentNotFound: return "contentNotFound";
    case Error::ContentSizeMismatch: return "contentSizeMismatch";
    case Error::InvalidChunkSize: return "invalidChunkSize";
    case Error::StreamOffsetMismatch: return "streamOffsetMismatch";
    case Error::StreamFailure: return "streamFailure";
    case Error::DigestMismatch: return "digestMismatch";
    case Error::AllocationFailure: return "allocationFailure";
    case Error::Cancelled: return "cancelled";
    }
    return "unknown";
}

struct CnmtProgressBridge {
    JNIEnv* env = nullptr;
    jobject listener = nullptr;
    jmethodID method = nullptr;
    jint recordIndex = 0;
    jint recordCount = 0;
    uint64_t bytesBeforeRecord = 0;
    jstring entryName = nullptr;
    bool callbackFailed = false;
};

bool notifyCnmtProgress(void* opaque, uint64_t bytesInCurrentEntry) {
    auto* const bridge = static_cast<CnmtProgressBridge*>(opaque);
    if (bridge == nullptr || bridge->env == nullptr || bridge->listener == nullptr ||
        bridge->method == nullptr) return false;
    const jlong totalBytes = static_cast<jlong>(bridge->bytesBeforeRecord + bytesInCurrentEntry);
    const jboolean keepGoing = bridge->env->CallBooleanMethod(
        bridge->listener, bridge->method, bridge->recordIndex,
        bridge->recordCount, totalBytes, bridge->entryName);
    if (bridge->env->ExceptionCheck()) {
        bridge->env->ExceptionClear();
        bridge->callbackFailed = true;
        return false;
    }
    return keepGoing == JNI_TRUE;
}

const char* pfs0ErrorName(peanuts::content::Pfs0Error error) {
    using peanuts::content::Pfs0Error;
    switch (error) {
    case Pfs0Error::None: return "none";
    case Pfs0Error::SourceChanged: return "sourceChanged";
    case Pfs0Error::ArchiveChanged: return "archiveChanged";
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


const char* xciErrorName(peanuts::content::XciError error);

std::string switchPackageNcaFailureJson(
    const peanuts::content::SwitchPackageNcaSourceResult& result) {
    using Error = peanuts::content::SwitchPackageNcaSourceError;
    const char* stage = "packageNcaSource";
    const char* error = "unknown";
    switch (result.error) {
    case Error::None: error = "none"; break;
    case Error::SourceChanged: stage = "packageSource"; error = "sourceChanged"; break;
    case Error::HeaderReadFailed: stage = "packageHeader"; error = "headerReadFailed"; break;
    case Error::UnsupportedPackageFormat: stage = "packageFormat"; error = "unsupportedPackageFormat"; break;
    case Error::Pfs0ParseFailed: stage = "pfs0Parse"; error = pfs0ErrorName(result.pfs0Error); break;
    case Error::XciParseFailed: stage = "xciInspect"; error = xciErrorName(result.xciError); break;
    case Error::NoNonEmptyNcaEntry: stage = "ncaEntry"; error = "noNonEmptyNcaEntry"; break;
    case Error::EntrySourceInvalid: stage = "ncaEntry"; error = "entrySourceInvalid"; break;
    case Error::AllocationFailure: error = "allocationFailure"; break;
    }
    std::ostringstream report;
    report << "{\"ok\":false,\"stage\":" << jsonQuoteUtf8(stage)
           << ",\"error\":" << jsonQuoteUtf8(error) << '}';
    return report.str();
}

jstring makeString(JNIEnv* env, const std::string& value) {
    return env->NewStringUTF(value.c_str());
}

std::string hexBytes(const uint8_t* bytes, size_t size) {
    static constexpr char hex[] = "0123456789abcdef";
    std::string result;
    result.reserve(size * 2u);
    for (size_t i = 0; i < size; ++i) {
        result.push_back(hex[(bytes[i] >> 4u) & 0x0Fu]);
        result.push_back(hex[bytes[i] & 0x0Fu]);
    }
    return result;
}

std::string hexU64(uint64_t value) {
    static constexpr char hex[] = "0123456789abcdef";
    std::string result(16, '0');
    for (size_t i = 0; i < 16; ++i) {
        result[15u - i] = hex[value & 0x0Fu];
        value >>= 4u;
    }
    return result;
}

struct ScopedBufferWipe {
    uint8_t* data = nullptr;
    size_t size = 0;
    ~ScopedBufferWipe() {
        peanuts_nca_secure_clear_key(data, size);
    }

};

const char* ncaSectionIntegrityErrorName(
    peanuts::content::NcaSectionIntegrityError error) {
    using Error = peanuts::content::NcaSectionIntegrityError;
    switch (error) {
    case Error::None: return "none";
    case Error::InvalidInput: return "invalidInput";
    case Error::HeaderTooSmall: return "fsHeaderTooSmall";
    case Error::InvalidSectionRange: return "invalidSectionRange";
    case Error::SectionOutOfBounds: return "sectionOutOfBounds";
    case Error::InvalidFileSystemType: return "invalidFileSystemType";
    case Error::UnsupportedHashType: return "unsupportedHashType";
    case Error::UnsupportedEncryptionType: return "unsupportedEncryptionType";
    case Error::AesCtrKeyUnavailable: return "aesCtrKeyUnavailable";
    case Error::HeaderSignatureUnverified: return "headerSignatureUnverified";
    case Error::UnsupportedStorageTransform: return "unsupportedStorageTransform";
    case Error::InvalidLayerCount: return "invalidLayerCount";
    case Error::InvalidBlockSize: return "invalidBlockSize";
    case Error::InvalidRegion: return "invalidHashOrDataRegion";
    case Error::RegionsOverlap: return "hashAndDataRegionsOverlap";
    case Error::HashRegionTooLarge: return "hashRegionTooLarge";
    case Error::HashRegionTooSmall: return "hashRegionTooSmall";
    case Error::AllocationFailure: return "allocationFailure";
    case Error::SourceReadFailure: return "sourceReadFailure";
    case Error::MasterHashMismatch: return "masterHashMismatch";
    case Error::DataHashMismatch: return "dataHashMismatch";
    }
    return "unknown";
}

bool isUnsupportedNcaSectionIntegrityError(
    peanuts::content::NcaSectionIntegrityError error) {
    using Error = peanuts::content::NcaSectionIntegrityError;
    return error == Error::UnsupportedHashType ||
           error == Error::UnsupportedEncryptionType ||
           error == Error::AesCtrKeyUnavailable ||
           error == Error::HeaderSignatureUnverified ||
           error == Error::UnsupportedStorageTransform;
}

const char* ncaMetaNcaErrorName(
    peanuts::content::NcaMetaNcaError error) {
    using Error = peanuts::content::NcaMetaNcaError;
    switch (error) {
    case Error::None: return "none";
    case Error::InvalidInput: return "invalidInput";
    case Error::NotMetaNca: return "notMetaNca";
    case Error::HeaderSignatureUnverified: return "headerSignatureUnverified";
    case Error::SectionIntegrityNotVerified: return "sectionIntegrityNotVerified";
    case Error::UnsupportedFileSystem: return "unsupportedFileSystem";
    case Error::UnsupportedSectionFormat: return "unsupportedSectionFormat";
    case Error::SourceChanged: return "sourceChanged";
    case Error::InvalidVerifiedRange: return "invalidVerifiedRange";
    case Error::PartitionFsParseFailed: return "partitionFsParseFailed";
    case Error::NoCnmtEntry: return "cnmtEntryNotFound";
    case Error::MultipleCnmtEntries: return "multipleCnmtEntries";
    case Error::CnmtTooLarge: return "cnmtTooLarge";
    case Error::CnmtReadFailed: return "cnmtReadFailed";
    case Error::CnmtParseFailed: return "cnmtParseFailed";
    case Error::CnmtDigestMismatch: return "cnmtDigestMismatch";
    case Error::CnmtExtendedMetadataInvalid: return "cnmtExtendedMetadataInvalid";
    }
    return "unknown";
}

const char* cnmtExtendedHeaderErrorName(
    peanuts::content::CnmtExtendedHeaderError error) {
    using Error = peanuts::content::CnmtExtendedHeaderError;
    switch (error) {
    case Error::None: return "none";
    case Error::InvalidInput: return "invalidInput";
    case Error::CnmtLayoutMismatch: return "cnmtLayoutMismatch";
    case Error::ExtendedHeaderSizeMismatch: return "extendedHeaderSizeMismatch";
    case Error::UnexpectedExtendedData: return "unexpectedExtendedData";
    case Error::DeclaredExtendedDataSizeMismatch: return "declaredExtendedDataSizeMismatch";
    case Error::UnsupportedSystemUpdateVersion: return "unsupportedSystemUpdateVersion";
    case Error::SystemUpdateCountOutOfRange: return "systemUpdateCountOutOfRange";
    case Error::InvalidFirmwareVariationFlag: return "invalidFirmwareVariationFlag";
    case Error::LayoutOutOfBounds: return "layoutOutOfBounds";
    case Error::PatchExtendedDataLayoutOutOfBounds: return "patchExtendedDataLayoutOutOfBounds";
    case Error::PatchExtendedDataCountMismatch: return "patchExtendedDataCountMismatch";
    }
    return "unknown";
}

bool readNcaEntryExact(void* context, uint64_t offset,
                       uint8_t* destination, size_t size) {
    auto* source = static_cast<peanuts::content::ReadOnlyByteSource*>(context);
    if (source == nullptr || destination == nullptr || !source->isStable())
        return false;
    if (!source->readAt(offset, destination, size))
        return false;
    return source->isStable();
}

uint64_t readLittleEndianU64(const uint8_t* bytes) {
    uint64_t value = 0;
    for (size_t i = 0; i < 8; ++i)
        value |= static_cast<uint64_t>(bytes[i]) << (i * 8u);
    return value;
}

struct NcaAesCtrReadContext {
    peanuts::content::ReadOnlyByteSource* source = nullptr;
    const uint8_t* key = nullptr;
    uint64_t upperIv = 0;
    bool decryptPerformed = false;
    uint64_t readAttempts = 0;
    uint64_t sourceReadFailures = 0;
    uint64_t decryptFailures = 0;
    uint64_t bytesDecrypted = 0;
    bool firstReadCaptured = false;
    uint64_t firstReadOffset = 0;
    uint64_t firstReadSize = 0;
    std::array<uint8_t, 32> firstReadSha256{};
};

bool readNcaEntryAesCtrPlaintext(void* context, uint64_t offset,
                                 uint8_t* destination, size_t size) {
    auto* readContext = static_cast<NcaAesCtrReadContext*>(context);
    if (readContext == nullptr || readContext->source == nullptr ||
        readContext->key == nullptr || destination == nullptr ||
        !readContext->source->isStable()) {
        return false;
    }

    ++readContext->readAttempts;
    if (!readContext->source->readAt(offset, destination, size) ||
        !readContext->source->isStable()) {
        ++readContext->sourceReadFailures;
        return false;
    }

    const auto decrypted =
        peanuts::content::NcaAesCtrSectionDecryptor::decryptAtOffset(
            destination, size, readContext->key,
            peanuts::content::NcaAesCtrSectionDecryptor::kKeyBytes,
            readContext->upperIv, offset);
    if (!decrypted.ok()) {
        ++readContext->decryptFailures;
        return false;
    }
    if (!readContext->source->isStable()) {
        ++readContext->sourceReadFailures;
        return false;
    }

    if (size != 0) {
        readContext->decryptPerformed = true;
        readContext->bytesDecrypted += static_cast<uint64_t>(size);
        if (!readContext->firstReadCaptured) {
            ams::crypto::Sha256Generator generator{};
            generator.Initialize();
            generator.Update(destination, size);
            generator.GetHash(
                readContext->firstReadSha256.data(),
                readContext->firstReadSha256.size());
            readContext->firstReadOffset = offset;
            readContext->firstReadSize = static_cast<uint64_t>(size);
            readContext->firstReadCaptured = true;
        }
    }
    return readContext->source->isStable();
}
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_inspectPfs0FileDescriptor(
    JNIEnv* env, jobject, jint fileDescriptor, jlong startOffset, jlong rangeLength) {
    try {
        if (!validAssetRange(startOffset, rangeLength))
            return makeString(env, R"({"ok":false,"stage":"packageRange","error":"invalidAssetRange"})");
        peanuts::content::FileDescriptorByteSource source(
            fileDescriptor, static_cast<uint64_t>(startOffset), assetRangeLength(rangeLength));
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
            report << "{\"name\":" << jsonQuoteUtf8(entry.name)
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
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_readFirstNcaEncryptedHeaderRegion(
    JNIEnv* env, jobject, jint fileDescriptor, jlong startOffset, jlong rangeLength) {
    using namespace peanuts::content;
    try {
        if (!validAssetRange(startOffset, rangeLength))
            return makeString(env, R"({"ok":false,"stage":"packageRange","error":"invalidAssetRange"})");
        FileDescriptorByteSource packageSource(
            fileDescriptor, static_cast<uint64_t>(startOffset), assetRangeLength(rangeLength));
        if (!packageSource.isValid())
            return makeString(env,
                "{\"ok\":false,\"stage\":\"fdSource\",\"error\":\"invalidOrNonRegularFileDescriptor\"}");

        SwitchPackageNcaSource selectedPackage;
        const auto selected = selectedPackage.open(packageSource);
        if (!selected.ok())
            return makeString(env, switchPackageNcaFailureJson(selected));
        ReadOnlyByteSource* const ncaSource = selectedPackage.entrySource();
        if (ncaSource == nullptr || !selectedPackage.isValid())
            return makeString(env,
                "{\"ok\":false,\"stage\":\"ncaEntry\",\"error\":\"entrySourceInvalid\"}");

        std::array<uint8_t, NcaHeaderRegionReader::kEncryptedRegionSize> encrypted{};
        const auto readResult = NcaHeaderRegionReader::readEncryptedRegion(
            *ncaSource, encrypted.data(), encrypted.size());
        if (!readResult.ok()) {
            const char* error = "unknown";
            switch (readResult.error) {
            case NcaHeaderRegionError::None: error = "none"; break;
            case NcaHeaderRegionError::InvalidDestination: error = "invalidDestination"; break;
            case NcaHeaderRegionError::BufferTooSmall: error = "bufferTooSmall"; break;
            case NcaHeaderRegionError::EntryTooSmall: error = "entryTooSmallForNcaHeaderRegion"; break;
            case NcaHeaderRegionError::SourceChanged: error = "sourceChanged"; break;
            case NcaHeaderRegionError::ReadFailed: error = "headerRegionReadFailed"; break;
            }
            std::ostringstream failure;
            failure << "{\"ok\":false,\"stage\":\"ncaHeaderRegion\",\"error\":"
                    << jsonQuoteUtf8(error) << '}';
            return makeString(env, failure.str());
        }

        const bool rawMagicVisible =
            encrypted[0x200] == 'N' && encrypted[0x201] == 'C' &&
            encrypted[0x202] == 'A' &&
            (encrypted[0x203] == '0' || encrypted[0x203] == '1' ||
             encrypted[0x203] == '2' || encrypted[0x203] == '3');

        std::ostringstream report;
        report << "{\"ok\":true,\"format\":"
               << jsonQuoteUtf8(selectedPackage.format())
               << ",\"entryName\":" << jsonQuoteUtf8(selectedPackage.entryName())
               << ",\"entrySize\":" << selectedPackage.entrySize()
               << ",\"encryptedHeaderRegionBytesRead\":" << readResult.bytesRead
               << ",\"encryptedHeaderRegionSize\":"
               << NcaHeaderRegionReader::kEncryptedRegionSize
               << ",\"rawMagicVisible\":" << (rawMagicVisible ? "true" : "false")
               << ",\"note\":\"Encrypted NCA header region read only from the selected PFS0 entry or XCI secure-partition HFS0 entry; no AES-XTS decryption, signature or integrity verification, CNMT parsing, ExeFS extraction or title launch was performed.\"}";
        return makeString(env, report.str());
    } catch (...) {
        return makeString(env,
            "{\"ok\":false,\"stage\":\"ncaHeaderRegionJNI\",\"error\":\"nativeException\"}");
    }
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_validateSwitchPackageFileDescriptor(
    JNIEnv* env, jobject, jint fileDescriptor, jlong startOffset, jlong rangeLength) {
    using namespace peanuts::content;
    try {
        if (!validAssetRange(startOffset, rangeLength))
            return makeString(env, R"({"ok":false,"stage":"packageRange","error":"invalidAssetRange"})");
        FileDescriptorByteSource source(
            fileDescriptor, static_cast<uint64_t>(startOffset), assetRangeLength(rangeLength));
        if (!source.isValid()) {
            return makeString(env,
                "{\"ok\":false,\"stage\":\"packageFd\",\"error\":\"invalidOrNonRegularFileDescriptor\"}");
        }
        std::array<std::uint8_t, 4> packageMagic{};
        std::array<std::uint8_t, 4> xciCardHeaderMagic{};
        const bool prefixRead =
            source.size() >= packageMagic.size() &&
            source.readAt(0, packageMagic.data(), packageMagic.size());
        const bool xciHeaderRead =
            source.size() >= 0x1104u &&
            source.readAt(0x1100u, xciCardHeaderMagic.data(), xciCardHeaderMagic.size());
        const std::size_t packageBytes = prefixRead ? packageMagic.size() : 0u;
        const std::size_t xciBytes = xciHeaderRead ? xciCardHeaderMagic.size() : 0u;

        const std::int32_t format = peanuts_diagnostic_detect_package_format(
            source.size(), packageMagic.data(), packageBytes,
            xciCardHeaderMagic.data(), xciBytes);
        if (format == 0 || format == 1) {
            const char* name = format == 0 ? "NSP" : "XCI";
            const char* signature = format == 0 ? "PFS0" : "HEAD";
            std::ostringstream report;
            report << "{\"ok\":true,\"stage\":\"packageInputValidation\",\"format\":"
                   << jsonQuoteUtf8(name) << ",\"signature\":"
                   << jsonQuoteUtf8(signature) << ",\"documentBytes\":"
                   << source.size()
                   << ",\"prefixRead\":" << (prefixRead ? "true" : "false")
                   << ",\"xciHeaderRead\":" << (xciHeaderRead ? "true" : "false")
                   << ",\"prefixHex\":" << jsonQuoteUtf8(hexBytes(packageMagic.data(), packageMagic.size()))
                   << ",\"xciHeaderHex\":" << jsonQuoteUtf8(hexBytes(xciCardHeaderMagic.data(), xciCardHeaderMagic.size()))
                   << ",\"assetStartOffset\":" << startOffset
                   << ",\"assetDeclaredLength\":" << rangeLength
                   << ",\"validatedBy\":\"Rust\"}";
            return makeString(env, report.str());
        }

        const char* error = "unsupportedPackageFormat";
        std::ostringstream detailBuilder;
        detailBuilder << "Logical document probes: offset 0 bytes="
                       << (prefixRead ? hexBytes(packageMagic.data(), packageMagic.size()) : "unreadable")
                       << "; offset 0x1100 bytes="
                       << (xciHeaderRead ? hexBytes(xciCardHeaderMagic.data(), xciCardHeaderMagic.size()) : "unreadable")
                       << "; asset start=" << startOffset << "; declared length=" << rangeLength << ".";
        std::string detail = detailBuilder.str();
        if (format == -2) {
            error = "packageTooSmall";
            detail = "The selected document range is too small to be an NSP or XCI.";
        } else if (format == -4) {
            error = "truncatedPfs0";
            detail = "The selected document starts with PFS0 but its archive header is truncated.";
        } else if (format == -1) {
            error = "packageHeaderReadFailed";
            detail = "The package signature could not be read from the selected seekable document range.";
        }
        std::ostringstream failure;
        failure << "{\"ok\":false,\"stage\":\"packageInputValidation\",\"error\":"
                << jsonQuoteUtf8(error) << ",\"documentBytes\":" << source.size()
                << ",\"prefixRead\":" << (prefixRead ? "true" : "false")
                << ",\"xciHeaderRead\":" << (xciHeaderRead ? "true" : "false")
                << ",\"prefixHex\":" << jsonQuoteUtf8(prefixRead ? hexBytes(packageMagic.data(), packageMagic.size()) : "unreadable")
                << ",\"xciHeaderHex\":" << jsonQuoteUtf8(xciHeaderRead ? hexBytes(xciCardHeaderMagic.data(), xciCardHeaderMagic.size()) : "unreadable")
                << ",\"assetStartOffset\":" << startOffset
                << ",\"assetDeclaredLength\":" << rangeLength
                << ",\"detail\":" << jsonQuoteUtf8(detail)
                << ",\"validatedBy\":\"Rust\"}";
        return makeString(env, failure.str());
    } catch (...) {
        return makeString(env,
            "{\"ok\":false,\"stage\":\"packageInputValidation\",\"error\":\"nativeException\"}");
    }
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_validateProdKeysFileDescriptor(
    JNIEnv* env, jobject, jint fileDescriptor) {
    using namespace peanuts::content;
    try {
        FileDescriptorByteSource source(fileDescriptor);
        if (!source.isValid()) {
            return makeString(env,
                "{\"ok\":false,\"stage\":\"prodKeysFd\",\"error\":\"invalidOrNonRegularFileDescriptor\"}");
        }
        const std::uint64_t fileBytes = source.size();
        const std::int32_t sizeStatus = peanuts_nca_prod_keys_validate_size(fileBytes);
        if (sizeStatus != 0) {
            const std::uint64_t maximumBytes = peanuts_nca_prod_keys_maximum_bytes();
            std::ostringstream failure;
            failure << "{\"ok\":false,\"stage\":\"prodKeysRead\",\"error\":\"fileSizeOutOfBounds\","
                    << "\"actualBytes\":" << fileBytes
                    << ",\"maximumBytes\":" << maximumBytes
                    << ",\"detail\":\"Select the small plaintext prod.keys text document, not firmware, a folder, or a package. No key contents are included.\","
                    << "\"validatedBy\":\"Rust\"}";
            return makeString(env, failure.str());
        }
        std::vector<std::uint8_t> keysText(static_cast<std::size_t>(fileBytes));
        ScopedBufferWipe keysTextWipe{keysText.data(), keysText.size()};
        if (!source.readAt(0, keysText.data(), keysText.size())) {
            return makeString(env,
                "{\"ok\":false,\"stage\":\"prodKeysRead\",\"error\":\"readFailed\"}");
        }
        std::array<std::uint8_t, kRustNcaHeaderKeyBytes> headerKey{};
        ScopedBufferWipe headerKeyWipe{headerKey.data(), headerKey.size()};
        const std::int32_t status = peanuts_nca_header_key_parse_prod_keys(
            keysText.data(), keysText.size(), headerKey.data(), headerKey.size());
        if (status != 0) {
            std::ostringstream failure;
            failure << "{\"ok\":false,\"stage\":\"prodKeysParse\",\"error\":"
                    << jsonQuoteUtf8(rustHeaderKeyErrorName(status))
                    << ",\"documentBytes\":" << fileBytes
                    << ",\"detail\":\"The selected text document must contain exactly one valid 32-byte header_key entry. Key contents are never included in the report.\"}";
            return makeString(env, failure.str());
        }
        peanuts_nca_secure_clear_key(headerKey.data(), headerKey.size());
        std::ostringstream report;
        report << "{\"ok\":true,\"stage\":\"prodKeysValidation\",\"documentBytes\":"
               << fileBytes
               << ",\"headerKeyPresent\":true,\"keyBytesRetained\":false,\"validatedBy\":\"Rust\"}";
        return makeString(env, report.str());
    } catch (...) {
        return makeString(env,
            "{\"ok\":false,\"stage\":\"prodKeysValidation\",\"error\":\"nativeException\"}");
    }
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_decryptFirstNcaHeaderRegion(
    JNIEnv* env, jobject, jint packageFileDescriptor, jlong packageStartOffset,
    jlong packageRangeLength, jint prodKeysFileDescriptor,
    jboolean verifyAllContents, jobject progressListener) {
    using namespace peanuts::content;
    try {
        if (!validAssetRange(packageStartOffset, packageRangeLength))
            return makeString(env, R"({"ok":false,"stage":"packageRange","error":"invalidAssetRange"})");
        FileDescriptorByteSource packageSource(
            packageFileDescriptor, static_cast<uint64_t>(packageStartOffset),
            assetRangeLength(packageRangeLength));
        if (!packageSource.isValid())
            return makeString(env,
                "{\"ok\":false,\"stage\":\"packageFd\",\"error\":\"invalidOrNonRegularFileDescriptor\"}");

        FileDescriptorByteSource keysSource(prodKeysFileDescriptor);
        if (!keysSource.isValid())
            return makeString(env,
                "{\"ok\":false,\"stage\":\"prodKeysFd\",\"error\":\"invalidOrNonRegularFileDescriptor\"}");

        const uint64_t keysSize = keysSource.size();
        const std::int32_t keysSizeStatus = peanuts_nca_prod_keys_validate_size(keysSize);
        if (keysSizeStatus != 0) {
            const std::uint64_t maximumBytes = peanuts_nca_prod_keys_maximum_bytes();
            std::ostringstream failure;
            failure << R"({"ok":false,"stage":"prodKeysRead","error":"fileSizeOutOfBounds","actualBytes":)"
                    << keysSize << R"(,"maximumBytes":)"
                    << maximumBytes
                    << R"(,"detail":"Selected file is empty or larger than the Rust-bounded prod.keys text-input limit. Select the small plaintext prod.keys file, not firmware, a folder, or a package. No key contents are included in this report.","validatedBy":"Rust"})";
            return makeString(env, failure.str());
        }
        std::vector<uint8_t> keysText(static_cast<size_t>(keysSize));
        ScopedBufferWipe keysTextWipe{keysText.data(), keysText.size()};
        if (!keysSource.readAt(0, keysText.data(), keysText.size()))
            return makeString(env,
                "{\"ok\":false,\"stage\":\"prodKeysRead\",\"error\":\"readFailed\"}");

        std::array<uint8_t, kRustNcaHeaderKeyBytes> headerKey{};
        ScopedBufferWipe headerKeyWipe{headerKey.data(), headerKey.size()};
        const std::int32_t keyStatus = peanuts_nca_header_key_parse_prod_keys(
            keysText.data(), keysText.size(), headerKey.data(), headerKey.size());
        if (keyStatus != 0) {
            std::ostringstream failure;
            failure << "{\"ok\":false,\"stage\":\"prodKeysParse\",\"error\":"
                    << jsonQuoteUtf8(rustHeaderKeyErrorName(keyStatus)) << '}';
            return makeString(env, failure.str());
        }

        SwitchPackageNcaSource selectedPackage;
        const auto packageResult = selectedPackage.open(packageSource);
        if (!packageResult.ok())
            return makeString(env, switchPackageNcaFailureJson(packageResult));

        // Meta containers use the conventional .cnmt.nca entry suffix. Enumerate
        // the complete PFS0/XCI-secure NCA catalog instead of assuming the first
        // arbitrary .nca belongs to the Meta content type.
        std::vector<SwitchPackageNcaEntryInfo> packageNcaEntries;
        const auto catalogResult =
            selectedPackage.enumerateNcaEntries(packageNcaEntries);
        if (!catalogResult.ok())
            return makeString(env, switchPackageNcaFailureJson(catalogResult));
        const auto metaNcaCount = static_cast<size_t>(std::count_if(
            packageNcaEntries.begin(), packageNcaEntries.end(),
            [](const SwitchPackageNcaEntryInfo& entry) {
                return entry.isContentMetaNca;
            }));
        if (metaNcaCount == 0) {
            return makeString(env,
                "{\"ok\":false,\"stage\":\"metaNcaScan\",\"error\":\"metaNcaEntryNotFound\",\"ncaEntryCount\":"+
                std::to_string(packageNcaEntries.size())+"}");
        }
        if (metaNcaCount != 1) {
            return makeString(env,
                "{\"ok\":false,\"stage\":\"metaNcaScan\",\"error\":\"multipleMetaNcaEntries\",\"metaNcaEntryCount\":"+
                std::to_string(metaNcaCount)+"}");
        }
        const auto metaEntry = std::find_if(
            packageNcaEntries.begin(), packageNcaEntries.end(),
            [](const SwitchPackageNcaEntryInfo& entry) {
                return entry.isContentMetaNca;
            });
        const std::string selectedMetaNcaName = metaEntry->name;
        const auto openedMetaEntry = selectedPackage.openEntry(selectedMetaNcaName);
        if (!openedMetaEntry.ok())
            return makeString(env, switchPackageNcaFailureJson(openedMetaEntry));
        ReadOnlyByteSource* const ncaSource = selectedPackage.entrySource();
        if (ncaSource == nullptr || !selectedPackage.isValid())
            return makeString(env,
                "{\"ok\":false,\"stage\":\"ncaEntry\",\"error\":\"entrySourceInvalid\"}");

        std::array<uint8_t, NcaHeaderRegionReader::kEncryptedRegionSize> encrypted{};
        const auto readResult = NcaHeaderRegionReader::readEncryptedRegion(
            *ncaSource, encrypted.data(), encrypted.size());
        if (!readResult.ok()) {
            const char* error = "unknown";
            switch (readResult.error) {
            case NcaHeaderRegionError::None: error = "none"; break;
            case NcaHeaderRegionError::InvalidDestination: error = "invalidDestination"; break;
            case NcaHeaderRegionError::BufferTooSmall: error = "bufferTooSmall"; break;
            case NcaHeaderRegionError::EntryTooSmall: error = "entryTooSmallForNcaHeaderRegion"; break;
            case NcaHeaderRegionError::SourceChanged: error = "sourceChanged"; break;
            case NcaHeaderRegionError::ReadFailed: error = "headerRegionReadFailed"; break;
            }
            std::ostringstream failure;
            failure << "{\"ok\":false,\"stage\":\"ncaHeaderRegion\",\"error\":"
                    << jsonQuoteUtf8(error) << '}';
            return makeString(env, failure.str());
        }

        std::array<uint8_t, NcaHeaderXtsDecryptor::kEncryptedHeaderRegionSize> plaintext{};
        ScopedBufferWipe plaintextWipe{plaintext.data(), plaintext.size()};
        NcaMainHeaderMetadata metadata{};
        const auto decrypted = NcaHeaderXtsDecryptor::decryptEncryptedRegion(
            encrypted.data(), encrypted.size(), headerKey.data(), headerKey.size(),
            selectedPackage.entrySize(), plaintext.data(), plaintext.size(), metadata);
        if (!decrypted.ok()) {
            const char* error = "unknown";
            switch (decrypted.error) {
            case NcaHeaderDecryptError::None: error = "none"; break;
            case NcaHeaderDecryptError::InvalidInput: error = "invalidInput"; break;
            case NcaHeaderDecryptError::InvalidKeySize: error = "invalidHeaderKeySize"; break;
            case NcaHeaderDecryptError::HeaderRegionTooSmall: error = "encryptedHeaderRegionTooSmall"; break;
            case NcaHeaderDecryptError::DestinationTooSmall: error = "plaintextBufferTooSmall"; break;
            case NcaHeaderDecryptError::EntryTooSmall: error = "ncaEntryTooSmall"; break;
            case NcaHeaderDecryptError::UnsupportedNcaVersion: error = "unsupportedOrInvalidNcaMagic"; break;
            case NcaHeaderDecryptError::InvalidDecryptedHeader: error = "decryptedHeaderRejectedByParser"; break;
            case NcaHeaderDecryptError::SectionHeaderHashMismatch: error = "sectionHeaderHashMismatch"; break;
            }
            std::ostringstream failure;
            failure << "{\"ok\":false,\"stage\":\"ncaHeaderDecrypt\",\"error\":"
                    << jsonQuoteUtf8(error)
                    << ",\"parserError\":" << static_cast<unsigned>(decrypted.parserError)
                    << ",\"sectionHeaderHashesVerified\":" << decrypted.sectionHeaderHashesVerified;
            if (decrypted.error == NcaHeaderDecryptError::SectionHeaderHashMismatch) {
                failure << ",\"sectionHeaderHashMismatchIndex\":"
                        << static_cast<unsigned>(decrypted.sectionHeaderHashMismatchIndex);
            }
            failure << '}';
            return makeString(env, failure.str());
        }

        peanuts_nca_secure_clear_key(headerKey.data(), headerKey.size());
        // Resolve the section AES-CTR key only when this NCA uses an internal
        // key-area key. A non-zero rights ID requires a title key from ticket
        // processing, which this phase intentionally does not implement.
        std::array<uint8_t, kRustKeyAreaKeyBytes> keyAreaAccessKey{};
        ScopedBufferWipe keyAreaAccessKeyWipe{
            keyAreaAccessKey.data(), keyAreaAccessKey.size()};
        std::array<uint8_t, kRustKeyAreaKeyBytes> ncaAesCtrKey{};
        ScopedBufferWipe ncaAesCtrKeyWipe{
            ncaAesCtrKey.data(), ncaAesCtrKey.size()};
        const bool hasRightsId = std::any_of(
            metadata.rightsId.begin(), metadata.rightsId.end(),
            [](uint8_t value) { return value != 0; });
        const char* ncaAesCtrKeyStatus = "notResolved";
        const char* ncaContentKeyRoute =
            hasRightsId ? "externalTitleKeyRequired" : "internalKeyArea";
        const char* keyAreaKeyClassName =
            metadata.keyIndex == 0 ? "application" :
            metadata.keyIndex == 1 ? "ocean" :
            metadata.keyIndex == 2 ? "system" : "unsupported";
        std::int32_t keyAreaAccessKeyParseStatus = -1;
        bool ncaAesCtrKeyUnwrapCompleted = false;
        if (hasRightsId) {
            ncaAesCtrKeyStatus = "rightsIdRequiresTitleKey";
        } else if (metadata.keyIndex == 0xFFu) {
            ncaAesCtrKeyStatus = "zeroKeyIndexUnsupported";
        } else {
            keyAreaAccessKeyParseStatus = peanuts_nca_key_area_key_parse_prod_keys(
                keysText.data(), keysText.size(),
                metadata.keyIndex, metadata.keyGeneration, metadata.keyGeneration2,
                keyAreaAccessKey.data(), keyAreaAccessKey.size());
            if (keyAreaAccessKeyParseStatus != 0) {
                ncaAesCtrKeyStatus = rustKeyAreaKeyErrorName(keyAreaAccessKeyParseStatus);
            } else {
                const auto unwrapResult = NcaKeyAreaDecryptor::decryptAesCtrKey(
                    plaintext.data() + 0x300u,
                    NcaKeyAreaDecryptor::kEncryptedKeyAreaSize,
                    keyAreaAccessKey.data(), keyAreaAccessKey.size(),
                    ncaAesCtrKey.data(), ncaAesCtrKey.size());
                ncaAesCtrKeyUnwrapCompleted = unwrapResult.ok();
                ncaAesCtrKeyStatus = unwrapResult.ok()
                    ? "unwrappedUnverified"
                    : "keyAreaUnwrapFailed";
            }
        }
        // Do not retain the full prod.keys text or either intermediate key.
        peanuts_nca_secure_clear_key(keysText.data(), keysText.size());
        peanuts_nca_secure_clear_key(keyAreaAccessKey.data(), keyAreaAccessKey.size());

        const auto sign1Status =
            verifyProductionNcaHeaderSign1(plaintext.data(), plaintext.size());
        const char* sign1StatusName = "signatureMismatch";
        switch (sign1Status) {
        case NcaSign1VerificationStatus::Verified: sign1StatusName = "verified"; break;
        case NcaSign1VerificationStatus::InvalidInput: sign1StatusName = "invalidInput"; break;
        case NcaSign1VerificationStatus::HeaderTooSmall: sign1StatusName = "headerTooSmall"; break;
        case NcaSign1VerificationStatus::UnsupportedKeyGeneration: sign1StatusName = "unsupportedKeyGeneration"; break;
        case NcaSign1VerificationStatus::SignatureMismatch: sign1StatusName = "signatureMismatch"; break;
        }
        // The metadata content type is acted on only after production Sign1
        // verification; a suffix alone is a catalog hint, not authentication.
        if (sign1Status == NcaSign1VerificationStatus::Verified &&
            metadata.contentType != NcaMetaNcaReader::kMetaContentType) {
            return makeString(env,
                "{\"ok\":false,\"stage\":\"metaNcaHeader\",\"error\":\"contentTypeIsNotMeta\",\"entryName\":"+
                jsonQuoteUtf8(selectedPackage.entryName())+"}");
        }

        // The decrypted header has already authenticated each present FsHeader
        // through its stored SHA-256 digest. Verify section data only for the
        // currently supported plain HierarchicalSha256Hash storage format.
        std::ostringstream sectionIntegrityReport;
        sectionIntegrityReport << '[';
        size_t sectionIntegrityCount = 0;
        size_t sectionIntegrityVerifiedCount = 0;
        size_t sectionIntegrityUnsupportedCount = 0;
        size_t sectionIntegrityFailedCount = 0;
        bool ncaAesCtrSectionDecryptionPerformed = false;
        bool ncaAesCtrSectionHashVerified = false;
        bool cnmtExtractionAttempted = false;
        NcaMetaNcaResult cnmtExtractionResult{};
        CnmtSummary cnmtSummary{};
        std::vector<CnmtContentRecord> cnmtContents;
        std::vector<CnmtContentMetaRecord> cnmtContentMeta;
        for (size_t i = 0; i < metadata.fileSystems.size(); ++i) {
            const auto& fsInfo = metadata.fileSystems[i];
            if (fsInfo.startSector == 0 && fsInfo.endSector == 0)
                continue;

            const uint8_t* const fsHeader =
                plaintext.data() + 0x400u +
                i * NcaSectionIntegrityVerifier::kFsHeaderSize;
            NcaSectionIntegrityResult result{};
            const bool aesCtrSection =
                fsHeader[4] == NcaSectionIntegrityVerifier::kEncryptionAesCtr;
            bool aesCtrDecryptUsed = false;
            NcaAesCtrReadContext aesCtrReadContext{};
            if (aesCtrSection) {
                if (sign1Status != NcaSign1VerificationStatus::Verified) {
                    result.error = NcaSectionIntegrityError::HeaderSignatureUnverified;
                } else if (!ncaAesCtrKeyUnwrapCompleted) {
                    result.error = NcaSectionIntegrityError::AesCtrKeyUnavailable;
                } else {
                    aesCtrReadContext.source = ncaSource;
                    aesCtrReadContext.key = ncaAesCtrKey.data();
                    aesCtrReadContext.upperIv = readLittleEndianU64(
                        fsHeader + NcaAesCtrSectionDecryptor::kUpperIvOffset);
                    result = NcaSectionIntegrityVerifier::verifyHierarchicalSha256(
                        fsHeader, NcaSectionIntegrityVerifier::kFsHeaderSize,
                        fsInfo, ncaSource->size(),
                        readNcaEntryAesCtrPlaintext, &aesCtrReadContext, true);
                    aesCtrDecryptUsed = aesCtrReadContext.decryptPerformed;
                }
            } else {
                result = NcaSectionIntegrityVerifier::verifyHierarchicalSha256(
                    fsHeader, NcaSectionIntegrityVerifier::kFsHeaderSize,
                    fsInfo, ncaSource->size(), readNcaEntryExact, ncaSource);
            }
            if (!ncaSource->isStable()) {
                return makeString(env,
                    "{\"ok\":false,\"stage\":\"ncaSectionIntegrity\",\"error\":\"sourceChanged\"}");
            }

            const bool verified = result.ok();
            const bool unsupported =
                isUnsupportedNcaSectionIntegrityError(result.error);
            if (aesCtrDecryptUsed) ncaAesCtrSectionDecryptionPerformed = true;
            if (verified) {
                ++sectionIntegrityVerifiedCount;
                if (aesCtrSection) ncaAesCtrSectionHashVerified = true;
            } else if (unsupported) {
                ++sectionIntegrityUnsupportedCount;
            } else {
                ++sectionIntegrityFailedCount;
            }

            if (!cnmtExtractionAttempted && verified &&
                metadata.contentType == NcaMetaNcaReader::kMetaContentType &&
                fsHeader[2] == NcaMetaNcaReader::kPartitionFsType &&
                sign1Status == NcaSign1VerificationStatus::Verified) {
                cnmtExtractionAttempted = true;
                if (aesCtrSection) {
                    NcaAesCtrReadContext cnmtReadContext{};
                    cnmtReadContext.source = ncaSource;
                    cnmtReadContext.key = ncaAesCtrKey.data();
                    cnmtReadContext.upperIv = readLittleEndianU64(
                        fsHeader + NcaAesCtrSectionDecryptor::kUpperIvOffset);
                    cnmtExtractionResult = NcaMetaNcaReader::extractCnmt(
                        metadata.contentType, fsHeader,
                        NcaSectionIntegrityVerifier::kFsHeaderSize,
                        result, *ncaSource,
                        readNcaEntryAesCtrPlaintext, &cnmtReadContext,
                        cnmtSummary, cnmtContents, cnmtContentMeta);
                } else {
                    cnmtExtractionResult = NcaMetaNcaReader::extractCnmt(
                        metadata.contentType, fsHeader,
                        NcaSectionIntegrityVerifier::kFsHeaderSize,
                        result, *ncaSource,
                        readNcaEntryExact, ncaSource,
                        cnmtSummary, cnmtContents, cnmtContentMeta);
                }
            } else if (!cnmtExtractionAttempted &&
                       metadata.contentType == NcaMetaNcaReader::kMetaContentType &&
                       fsHeader[2] == NcaMetaNcaReader::kPartitionFsType &&
                       sign1Status != NcaSign1VerificationStatus::Verified) {
                cnmtExtractionAttempted = true;
                cnmtExtractionResult.error =
                    NcaMetaNcaError::HeaderSignatureUnverified;
            }

            if (sectionIntegrityCount++ != 0)
                sectionIntegrityReport << ',';
            sectionIntegrityReport
                << "{\"sectionIndex\":" << i
                << ",\"fsType\":" << static_cast<unsigned>(fsHeader[2])
                << ",\"hashType\":" << static_cast<unsigned>(fsHeader[3])
                << ",\"encryptionType\":" << static_cast<unsigned>(fsHeader[4])
                << ",\"status\":\""
                << (verified ? "verified" : (unsupported ? "unsupported" : "failed"))
                << "\",\"error\":\""
                << ncaSectionIntegrityErrorName(result.error)
                << "\",\"blocksVerified\":" << result.blocksVerified;
            if (result.mismatchBlockIndex !=
                std::numeric_limits<uint64_t>::max()) {
                sectionIntegrityReport
                    << ",\"mismatchBlockIndex\":"
                    << result.mismatchBlockIndex;
            }
            if (aesCtrSection && aesCtrReadContext.source != nullptr) {
                sectionIntegrityReport
                    << ",\"aesCtrUpperIv\":"
                    << jsonQuoteUtf8(hexU64(aesCtrReadContext.upperIv))
                    << ",\"aesCtrReadAttempts\":"
                    << aesCtrReadContext.readAttempts
                    << ",\"aesCtrSourceReadFailures\":"
                    << aesCtrReadContext.sourceReadFailures
                    << ",\"aesCtrDecryptFailures\":"
                    << aesCtrReadContext.decryptFailures
                    << ",\"aesCtrBytesDecrypted\":"
                    << aesCtrReadContext.bytesDecrypted
                    << ",\"firstDecryptedReadCaptured\":"
                    << (aesCtrReadContext.firstReadCaptured ? "true" : "false");
                if (aesCtrReadContext.firstReadCaptured) {
                    sectionIntegrityReport
                        << ",\"masterHashRegionReadOffset\":"
                        << aesCtrReadContext.firstReadOffset
                        << ",\"masterHashRegionReadBytes\":"
                        << aesCtrReadContext.firstReadSize
                        << ",\"masterHashRegionPlaintextSha256\":"
                        << jsonQuoteUtf8(hexBytes(
                            aesCtrReadContext.firstReadSha256.data(),
                            aesCtrReadContext.firstReadSha256.size()))
                        << ",\"masterHashExpectedSha256\":"
                        << jsonQuoteUtf8(hexBytes(fsHeader + 0x08u, 32u));
                }
            }
            sectionIntegrityReport << '}';
        }
        sectionIntegrityReport << ']';
        if (ncaAesCtrSectionHashVerified)
            ncaAesCtrKeyStatus = "validatedBySectionHash";
        if (!cnmtExtractionAttempted) {
            cnmtExtractionResult.error =
                NcaMetaNcaError::SectionIntegrityNotVerified;
        }
        // Retail CNMT carries the digest generated for its development
        // counterpart, so recomputing it over retail bytes is not a valid
        // authenticity check. The extraction path above is reached only after
        // production NCA Sign1 and section HierarchicalSha256 verification.
        // Require the format's trailing digest field to be present, but keep
        // trailingDigestVerified=false and authenticate the CNMT bytes through
        // the containing NCA instead.
        if (cnmtExtractionResult.ok() && !cnmtSummary.trailingDigestPresent) {
            cnmtExtractionResult.error = NcaMetaNcaError::CnmtParseFailed;
            cnmtSummary = {};
            cnmtContents.clear();
            cnmtContentMeta.clear();
        }
        peanuts_nca_secure_clear_key(ncaAesCtrKey.data(), ncaAesCtrKey.size());

        CnmtPackageCatalogSummary cnmtPackageCatalogSummary{};
        CnmtPackageCatalogResult cnmtPackageCatalogResult{};
        const bool cnmtPackageCatalogVerificationAttempted =
            cnmtExtractionResult.ok();
        if (cnmtPackageCatalogVerificationAttempted) {
            cnmtPackageCatalogResult = CnmtPackageCatalogVerifier::verify(
                packageNcaEntries, cnmtContents, cnmtPackageCatalogSummary);
        }

        const bool contentHashVerificationRequested = verifyAllContents == JNI_TRUE;
        bool contentHashVerificationPassed = false;
        size_t contentHashVerifiedCount = 0;
        uint64_t contentHashBytesHashed = 0;
        const char* contentHashVerificationStatus = "notRequested";
        if (contentHashVerificationRequested) {
            contentHashVerificationStatus = "notStarted";
            jclass progressClass = progressListener != nullptr
                ? env->GetObjectClass(progressListener) : nullptr;
            jmethodID progressMethod = progressClass != nullptr
                ? env->GetMethodID(progressClass, "onProgress", "(IIJLjava/lang/String;)Z")
                : nullptr;
            if (progressClass != nullptr) env->DeleteLocalRef(progressClass);
            if (progressMethod == nullptr) {
                if (env->ExceptionCheck()) env->ExceptionClear();
                contentHashVerificationStatus = "progressListenerUnavailable";
            } else if (!cnmtExtractionResult.ok()) {
                contentHashVerificationStatus = "cnmtNotParsed";
            } else if (!cnmtPackageCatalogResult.ok()) {
                contentHashVerificationStatus = "packageCatalogRejected";
            } else if (cnmtContents.empty()) {
                contentHashVerificationStatus = "emptyContentCatalog";
            } else {
                contentHashVerificationStatus = "verified";
                for (size_t i = 0; i < cnmtContents.size(); ++i) {
                    const std::string entryName =
                        CnmtContentHashVerifier::makeNcaEntryName(cnmtContents[i].contentId);
                    const auto opened = selectedPackage.openEntry(entryName);
                    if (!opened.ok()) {
                        contentHashVerificationStatus = "entryOpenFailed";
                        break;
                    }
                    ReadOnlyByteSource* const entrySource = selectedPackage.entrySource();
                    if (entrySource == nullptr || !selectedPackage.isValid()) {
                        contentHashVerificationStatus = "entrySourceInvalid";
                        break;
                    }
                    jstring progressEntryName = env->NewStringUTF(entryName.c_str());
                    if (progressEntryName == nullptr) {
                        if (env->ExceptionCheck()) env->ExceptionClear();
                        contentHashVerificationStatus = "progressCallbackAllocationFailed";
                        break;
                    }
                    CnmtProgressBridge progressBridge{
                        env, progressListener, progressMethod,
                        static_cast<jint>(i + 1),
                        static_cast<jint>(cnmtContents.size()),
                        contentHashBytesHashed, progressEntryName, false};
                    const auto verified = CnmtContentHashVerifier::verifyEntry(
                        *entrySource, cnmtContents[i],
                        CnmtContentHashVerifier::kDefaultChunkBytes,
                        notifyCnmtProgress, &progressBridge);
                    env->DeleteLocalRef(progressEntryName);
                    contentHashBytesHashed += verified.bytesHashed;
                    if (!verified.ok()) {
                        contentHashVerificationStatus =
                            verified.error == CnmtContentVerificationError::Cancelled &&
                            progressBridge.callbackFailed
                                ? "progressCallbackFailed"
                                : cnmtContentVerificationErrorName(verified.error);
                        break;
                    }
                    ++contentHashVerifiedCount;
                }
                contentHashVerificationPassed =
                    contentHashVerifiedCount == cnmtContents.size() &&
                    std::string(contentHashVerificationStatus) == "verified";
            }
            const auto restoredMetaEntry = selectedPackage.openEntry(selectedMetaNcaName);
            if (!restoredMetaEntry.ok()) {
                contentHashVerificationPassed = false;
                contentHashVerificationStatus = "metaEntryRestoreFailed";
            }
            if (!selectedPackage.isValid()) {
                contentHashVerificationPassed = false;
                contentHashVerificationStatus = "packageSourceChanged";
            }
        }

        if (!selectedPackage.isValid()) {
            return makeString(env,
                "{\"ok\":false,\"stage\":\"packageSource\",\"error\":\"sourceChanged\"}");
        }

        const bool sectionIntegrityVerified =
            sectionIntegrityCount != 0 &&
            sectionIntegrityVerifiedCount == sectionIntegrityCount;
        const char* sectionIntegrityStatus = "noSections";
        if (sectionIntegrityVerified) {
            sectionIntegrityStatus = "verified";
        } else if (sectionIntegrityFailedCount != 0) {
            sectionIntegrityStatus = "failed";
        } else if (sectionIntegrityUnsupportedCount != 0 &&
                   sectionIntegrityVerifiedCount != 0) {
            sectionIntegrityStatus = "partial";
        } else if (sectionIntegrityUnsupportedCount != 0) {
            sectionIntegrityStatus = "unsupported";
        }

        std::ostringstream report;
        report << "{\"ok\":true,\"format\":" << jsonQuoteUtf8(selectedPackage.format()) << ",\"entryName\":"
               << jsonQuoteUtf8(selectedPackage.entryName())
               << ",\"entrySize\":" << selectedPackage.entrySize()
               << ",\"ncaCatalogEntryCount\":" << packageNcaEntries.size()
               << ",\"encryptedHeaderRegionBytesRead\":" << readResult.bytesRead
               << ",\"decryptedHeaderRegionBytes\":" << decrypted.bytesDecrypted
               << ",\"ncaFormat\":\"NCA" << static_cast<unsigned>(metadata.formatVersion) << '"'
               << ",\"contentSize\":" << metadata.contentSize
               << ",\"programId\":" << jsonQuoteUtf8(hexU64(metadata.programId))
               << ",\"contentIndex\":" << metadata.contentIndex
               << ",\"contentType\":" << static_cast<unsigned>(metadata.contentType)
               << ",\"distributionType\":" << static_cast<unsigned>(metadata.distributionType)
               << ",\"keyGeneration\":" << static_cast<unsigned>(metadata.keyGeneration)
               << ",\"keyGeneration2\":" << static_cast<unsigned>(metadata.keyGeneration2)
               << ",\"properKeyGeneration\":" << static_cast<unsigned>(metadata.properKeyGeneration)
               << ",\"keyIndex\":" << static_cast<unsigned>(metadata.keyIndex)
               << ",\"keyAreaKeyClass\":" << jsonQuoteUtf8(keyAreaKeyClassName)
               << ",\"keyAreaKeyGeneration\":" << static_cast<unsigned>(metadata.properKeyGeneration)
               << ",\"prodKeysKeyAreaIndex\":"
               << static_cast<unsigned>(metadata.properKeyGeneration == 0
                    ? 0 : metadata.properKeyGeneration - 1u)
               << ",\"keyAreaKeyParseStatus\":" << keyAreaAccessKeyParseStatus
               << ",\"contentKeyRoute\":" << jsonQuoteUtf8(ncaContentKeyRoute)
               << ",\"rightsIdPresent\":" << (hasRightsId ? "true" : "false")
               << ",\"rightsId\":" << jsonQuoteUtf8(hexBytes(metadata.rightsId.data(), metadata.rightsId.size()))
               << ",\"ncaAesCtrKeyStatus\":" << jsonQuoteUtf8(ncaAesCtrKeyStatus)
                << ",\"ncaAesCtrKeyUnwrapCompleted\":" << (ncaAesCtrKeyUnwrapCompleted ? "true" : "false")
                << ",\"ncaAesCtrSectionDecryptionPerformed\":" << (ncaAesCtrSectionDecryptionPerformed ? "true" : "false")
                << ",\"fileSystemTable\":[";
        for (size_t i = 0; i < metadata.fileSystems.size(); ++i) {
            if (i != 0) report << ',';
            const auto& fs = metadata.fileSystems[i];
            report << "{\"startSector\":" << fs.startSector
                   << ",\"endSector\":" << fs.endSector
                   << ",\"hashSectors\":" << fs.hashSectors
                   << ",\"reserved\":" << fs.reserved << '}';
        }
        report << "],\"headerSignatureVerified\":"
               << (sign1Status == NcaSign1VerificationStatus::Verified ? "true" : "false")
               << ",\"headerSignatureStatus\":" << jsonQuoteUtf8(sign1StatusName)
               << ",\"header1SignatureKeyGeneration\":"
               << static_cast<unsigned>(plaintext[0x221])
                << ",\"sectionHeaderHashesVerified\":true"
                << ",\"sectionHeaderHashesVerifiedCount\":"
                << decrypted.sectionHeaderHashesVerified
               << ",\"sectionIntegrityVerified\":"
               << (sectionIntegrityVerified ? "true" : "false")
               << ",\"sectionIntegrityStatus\":"
               << jsonQuoteUtf8(sectionIntegrityStatus)
               << ",\"sectionIntegritySectionCount\":"
               << sectionIntegrityCount
               << ",\"sectionIntegrityVerifiedCount\":"
               << sectionIntegrityVerifiedCount
               << ",\"sectionIntegrityUnsupportedCount\":"
               << sectionIntegrityUnsupportedCount
               << ",\"sectionIntegrityFailedCount\":"
               << sectionIntegrityFailedCount
               << ",\"sectionIntegrityResults\":"
               << sectionIntegrityReport.str()
               << ",\"cnmtParsed\":" << (cnmtExtractionResult.ok() ? "true" : "false")
               << ",\"cnmtStatus\":" << jsonQuoteUtf8(ncaMetaNcaErrorName(cnmtExtractionResult.error))
               << ",\"cnmtEntryName\":" << jsonQuoteUtf8(cnmtExtractionResult.cnmtEntryName)
               << ",\"cnmtEntrySize\":" << cnmtExtractionResult.cnmtEntrySize
               << ",\"cnmtTitleId\":" << jsonQuoteUtf8(hexU64(cnmtSummary.titleId))
               << ",\"cnmtVersion\":" << cnmtSummary.version
               << ",\"cnmtType\":" << static_cast<unsigned>(cnmtSummary.contentMetaType)
               << ",\"cnmtContentCount\":" << cnmtSummary.contentCount
               << ",\"cnmtContentMetaCount\":" << cnmtSummary.contentMetaCount
               << ",\"cnmtContentCatalogVerified\":"
               << (cnmtPackageCatalogVerificationAttempted && cnmtPackageCatalogResult.ok() ? "true" : "false")
               << ",\"cnmtContentCatalogStatus\":"
               << jsonQuoteUtf8(cnmtPackageCatalogVerificationAttempted
                    ? cnmtPackageCatalogErrorName(cnmtPackageCatalogResult.error)
                    : "notAttempted")
               << ",\"cnmtContentCatalogMatchedCount\":"
               << cnmtPackageCatalogSummary.matchedContentRecordCount
               << ",\"cnmtContentCatalogRecordCount\":"
               << cnmtPackageCatalogSummary.contentRecordCount
               << ",\"cnmtContentHashVerificationRequested\":"
               << (contentHashVerificationRequested ? "true" : "false")
               << ",\"cnmtContentHashVerificationPassed\":"
               << (contentHashVerificationPassed ? "true" : "false")
               << ",\"cnmtContentHashVerificationStatus\":"
               << jsonQuoteUtf8(contentHashVerificationStatus)
               << ",\"cnmtContentHashVerifiedCount\":" << contentHashVerifiedCount
               << ",\"cnmtContentHashRecordCount\":" << cnmtContents.size()
               << ",\"cnmtContentHashBytesHashed\":" << contentHashBytesHashed
               << ",\"cnmtTrailingDigestPresent\":" << (cnmtSummary.trailingDigestPresent ? "true" : "false")
               << ",\"cnmtTrailingDigestVerified\":"
               << (cnmtSummary.trailingDigestVerified ? "true" : "false")
               << ",\"cnmtTrailingDigestVerificationStatus\":"
                << jsonQuoteUtf8(cnmtSummary.trailingDigestPresent
                    ? "opaqueRetailDigest; authenticatedByNcaSign1AndSectionTree"
                    : "missingOrNotParsed")
               << ",\"cnmtExtendedHeaderError\":"
               << jsonQuoteUtf8(cnmtExtendedHeaderErrorName(
                    cnmtExtractionResult.extendedHeaderError))
               << ",\"cnmtExtendedHeaderRecognized\":"
               << (cnmtExtractionResult.extendedMetadata.recognizedType ? "true" : "false")
               << ",\"cnmtExtendedHeaderValidated\":"
               << (cnmtExtractionResult.extendedMetadata.extendedHeaderValidated ? "true" : "false")
               << ",\"cnmtExtendedDataSizeValidated\":"
               << (cnmtExtractionResult.extendedMetadata.extendedDataSizeValidated ? "true" : "false")
               << ",\"cnmtExtendedDataStructureValidated\":"
               << (cnmtExtractionResult.extendedMetadata.nestedExtendedDataValidated ? "true" : "false")
               << ",\"cnmtExtendedDataOpaque\":"
               << (cnmtExtractionResult.extendedMetadata.extendedDataOpaque ? "true" : "false")
               << ",\"cnmtDeclaredExtendedDataSize\":"
               << cnmtExtractionResult.extendedMetadata.declaredExtendedDataSize
               << ",\"cnmtApplicationId\":"
               << jsonQuoteUtf8(hexU64(cnmtExtractionResult.extendedMetadata.applicationId))
               << ",\"cnmtPatchId\":"
               << jsonQuoteUtf8(hexU64(cnmtExtractionResult.extendedMetadata.patchId))
               << ",\"cnmtDataPatchId\":"
               << jsonQuoteUtf8(hexU64(cnmtExtractionResult.extendedMetadata.dataPatchId))
               << ",\"cnmtRequiredSystemVersion\":"
               << cnmtExtractionResult.extendedMetadata.requiredSystemVersion
               << ",\"cnmtRequiredApplicationVersion\":"
               << cnmtExtractionResult.extendedMetadata.requiredApplicationVersion
               << ",\"cnmtContentAccessibilities\":"
               << static_cast<unsigned>(cnmtExtractionResult.extendedMetadata.contentAccessibilities)
               << ",\"cnmtSystemUpdateDataVersion\":"
               << cnmtExtractionResult.extendedMetadata.systemUpdateDataVersion
               << ",\"cnmtFirmwareVariationCount\":"
               << cnmtExtractionResult.extendedMetadata.firmwareVariationCount
               << ",\"cnmtFirmwareVariationMetaCount\":"
               << cnmtExtractionResult.extendedMetadata.firmwareVariationMetaCount
               << ",\"cnmtPatchHistoryCount\":"
               << cnmtExtractionResult.extendedMetadata.patchHistoryCount
               << ",\"cnmtPatchDeltaHistoryCount\":"
               << cnmtExtractionResult.extendedMetadata.patchDeltaHistoryCount
               << ",\"cnmtPatchDeltaCount\":"
               << cnmtExtractionResult.extendedMetadata.patchDeltaCount
               << ",\"cnmtPatchFragmentSetCount\":"
               << cnmtExtractionResult.extendedMetadata.patchFragmentSetCount
               << ",\"cnmtPatchHistoryContentCount\":"
               << cnmtExtractionResult.extendedMetadata.patchHistoryContentCount
               << ",\"cnmtPatchDeltaContentCount\":"
               << cnmtExtractionResult.extendedMetadata.patchDeltaContentCount
               << ",\"cnmtPatchFragmentIndicatorCount\":"
               << cnmtExtractionResult.extendedMetadata.patchFragmentIndicatorCount
               << ",\"exefsExtracted\":false"
               << ",\"titleLaunched\":false"
               << ",\"note\":\"AES-XTS header decryption and structural main-header parsing passed. Every present 0x200-byte FsHeader matched its stored SHA-256 digest. Each present section is reported as verified, unsupported or failed. Supported unencrypted and zero-rights-ID AES-CTR sections use the HierarchicalSha256Hash verifier; AES-CTR reads are decrypted per requested range before the hash layer is checked. Production RSA-PSS Sign1 is required before CNMT extraction. The Meta NCA is selected from the package's .cnmt.nca catalog and its verified PartitionFS data is parsed for a single .cnmt entry; the retail CNMT trailer is preserved as an opaque development-counterpart digest; production NCA Sign1 and the section HierarchicalSha256 tree authenticate the CNMT bytes, while referenced-content NCA SHA-256 hashes are checked separately. Sign2, ticket/rights processing, ExeFS/RomFS extraction and title launch remain unimplemented. The NCA key-area AES-CTR key is reported as unwrapped only when the rights ID is zero and the matching key-area access key is available, and is upgraded to validatedBySectionHash only after supported decrypted section data passes its hierarchical SHA-256 checks. prod.keys contents and intermediate keys are wiped from working buffers and are not persisted by the app. The NCA entry is viewed directly from PFS0 data or the validated XCI secure HFS0 partition without materializing the package or NCA.\"}";
        return makeString(env, report.str());
    } catch (...) {
        return makeString(env,
            "{\"ok\":false,\"stage\":\"ncaHeaderDecryptJNI\",\"error\":\"nativeException\"}");
    }
}

namespace {
const char* xciErrorName(peanuts::content::XciError error) {
    using Error = peanuts::content::XciError;
    switch (error) {
    case Error::None: return "none";
    case Error::SourceChanged: return "sourceChanged";
    case Error::HeaderTooSmall: return "cardHeaderTooSmall";
    case Error::CardHeaderReadFailed: return "cardHeaderReadFailed";
    case Error::InvalidCardHeaderMagic: return "invalidCardHeaderMagic";
    case Error::UnsupportedPartitionOffset: return "unsupportedPartitionOffset";
    case Error::InvalidPartitionHeaderSize: return "invalidPartitionHeaderSize";
    case Error::PartitionHeaderOutOfBounds: return "partitionHeaderOutOfBounds";
    case Error::RootHfs0ParseFailed: return "rootHfs0ParseFailed";
    case Error::RootHeaderSizeMismatch: return "rootHeaderSizeMismatch";
    case Error::RootHeaderHashReadFailed: return "rootHeaderHashReadFailed";
    case Error::RootHeaderHashMismatch: return "rootHeaderHashMismatch";
    case Error::InvalidRootPartitionSet: return "invalidRootPartitionSet";
    case Error::SecurePartitionMissing: return "securePartitionMissing";
    case Error::SecurePartitionHashFailed: return "securePartitionHashFailed";
    case Error::SecurePartitionParseFailed: return "securePartitionParseFailed";
    case Error::SecureEntryHashFailed: return "secureEntryHashFailed";
    case Error::SecureHashBudgetExceeded: return "secureHashBudgetExceeded";
    case Error::AllocationFailure: return "allocationFailure";
    }
    return "unknown";
}
} // namespace

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_inspectSwitchPackageFileDescriptor(
    JNIEnv* env, jobject, jint fileDescriptor, jlong startOffset, jlong rangeLength) {
    using namespace peanuts::content;
    try {
        if (!validAssetRange(startOffset, rangeLength))
            return makeString(env, R"({"ok":false,"stage":"packageRange","error":"invalidAssetRange"})");
        FileDescriptorByteSource source(
            fileDescriptor, static_cast<uint64_t>(startOffset), assetRangeLength(rangeLength));
        if (!source.isValid())
            return makeString(env,
                "{\"ok\":false,\"stage\":\"fdSource\",\"error\":\"invalidOrNonRegularFileDescriptor\"}");

        std::array<uint8_t, 4> magic{};
        if (!source.readAt(0, magic.data(), magic.size()))
            return makeString(env,
                "{\"ok\":false,\"stage\":\"packageHeader\",\"error\":\"headerReadFailed\"}");

        // NSP is PFS0 at byte zero. Delegate to the established metadata
        // reader so its same-source and range-validation behavior is unchanged.
        if (magic[0] == 'P' && magic[1] == 'F' &&
            magic[2] == 'S' && magic[3] == '0') {
            return Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_inspectPfs0FileDescriptor(
                env, nullptr, fileDescriptor, startOffset, rangeLength);
        }

        // Do not classify every non-PFS0 file as XCI. A valid retail XCI
        // carries the CardHeader "HEAD" signature at card-header offset + 0x100.
        constexpr uint64_t cardMagicOffset = XciReader::kCardHeaderOffset + 0x100u;
        std::array<uint8_t, 4> cardMagic{};
        if (source.size() < cardMagicOffset + cardMagic.size() ||
            !source.readAt(cardMagicOffset, cardMagic.data(), cardMagic.size()) ||
            cardMagic != std::array<uint8_t, 4>{'H', 'E', 'A', 'D'}) {
            return makeString(env,
                R"({"ok":false,"stage":"packageFormat","error":"unsupportedPackageFormat","detail":"Expected PFS0 at offset 0 (NSP) or XCI CardHeader HEAD at offset 0x1100 (XCI). Check that the selected file is an actual NSP/XCI document."})");
        }

        XciReader reader;
        const auto result = reader.parse(source);
        if (!result.ok()) {
            std::ostringstream failure;
            failure << "{\"ok\":false,\"format\":\"XCI\",\"stage\":\"xciInspect\",\"error\":"
                    << peanuts::util::jsonQuoteUtf8(xciErrorName(result.error)) << '}';
            return makeString(env, failure.str());
        }

        constexpr size_t kMaximumReportedEntries = 24;
        const auto& rootEntries = reader.rootArchive().entries();
        const auto& secureEntries = reader.secureArchive().entries();
        std::ostringstream report;
        report << "{\"ok\":true,\"format\":\"XCI\",\"packageId\":"
               << peanuts::util::jsonQuoteUtf8(reader.packageIdHex())
               << ",\"rootHfs0Offset\":" << reader.rootHfs0Offset()
               << ",\"rootHfs0HeaderSize\":" << reader.rootHeaderSize()
               << ",\"rootHeaderHashVerified\":true"
               << ",\"rootPartitionCount\":" << result.rootPartitionCount
               << ",\"rootPartitionHashesVerified\":" << result.rootPartitionHashesVerified
               << ",\"rootPartitionHashBytesVerified\":" << result.rootPartitionHashBytesVerified
               << ",\"rootPartitions\":[";
        for (size_t i = 0; i < rootEntries.size(); ++i) {
            if (i != 0) report << ',';
            const auto& entry = rootEntries[i];
            report << "{\"name\":" << peanuts::util::jsonQuoteUtf8(entry.name)
                   << ",\"offset\":" << entry.offset
                   << ",\"size\":" << entry.size
                   << ",\"hashedSize\":" << entry.hashedSize << '}';
        }
        const size_t reportedSecureEntries =
            secureEntries.size() < kMaximumReportedEntries
                ? secureEntries.size() : kMaximumReportedEntries;
        report << "],\"securePartitionHashVerified\":true"
               << ",\"secureEntryCount\":" << result.secureEntryCount
               << ",\"secureNcaCount\":" << result.secureNcaCount
               << ",\"secureEntryHashesVerified\":"
               << result.secureEntryHashesVerified
               << ",\"secureHashBytesVerified\":"
               << result.secureHashBytesVerified
               << ",\"secureEntries\":[";
        size_t emitted = 0;
        for (const auto& entry : secureEntries) {
            if (emitted >= reportedSecureEntries) break;
            if (emitted++ != 0) report << ',';
            report << "{\"name\":" << peanuts::util::jsonQuoteUtf8(entry.name)
                   << ",\"size\":" << entry.size
                   << ",\"hashedSize\":" << entry.hashedSize
                   << ",\"hashVerified\":true}";
        }
        report << "],\"secureEntriesTruncated\":"
               << (secureEntries.size() > reportedSecureEntries ? "true" : "false")
               << ",\"cardHeaderSignatureVerified\":false"
               << ",\"cnmtParsed\":false,\"ncaDecrypted\":false"
               << ",\"exefsExtracted\":false,\"titleLaunched\":false"
               << ",\"note\":\"XCI CardHeader magic and root HFS0 SHA-256 were validated; the secure HFS0 partition and each declared secure-entry prefix hash passed. The RSA CardHeader signature, NCA content decryption, rights processing, CNMT/ExeFS extraction and title launch are separate unfinished stages.\"}";
        return makeString(env, report.str());
    } catch (...) {
        return makeString(env,
            "{\"ok\":false,\"stage\":\"xciJNI\",\"error\":\"nativeException\"}");
    }
}


extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_inspectSwitchPackageFileDescriptorRust(
    JNIEnv* env, jobject, jint fileDescriptor, jlong startOffset, jlong rangeLength) {
    if (fileDescriptor < 0 || !validAssetRange(startOffset, rangeLength)) {
        return makeString(env,
            R"({"ok":false,"stage":"fdDuplicate","error":"invalidFileDescriptorOrRange"})");
    }

    // SAFETY: dup creates an independent descriptor. Ownership of this copy is
    // transferred to Rust, whose File wrapper closes it on every return path.
    const int ownedFd = ::dup(fileDescriptor);
    if (ownedFd < 0) {
        return makeString(env,
            R"({"ok":false,"stage":"fdDuplicate","error":"dupFailed"})");
    }

    PeanutsPackageInspectionReport report{};
    const std::int32_t status = peanuts_package_inspect_owned_fd_range(
        ownedFd, static_cast<uint64_t>(startOffset), assetRangeLength(rangeLength), &report);
    const bool ok = status == 0 &&
                    report.abi_version == 1 &&
                    report.status == 0 &&
                    (report.format == 1 || report.format == 2);

    const char* format = report.format == 1 ? "PFS0" :
                         report.format == 2 ? "XCI" : "unknown";
    const char* error = "none";
    switch (status) {
    case 0: error = "none"; break;
    case -1: error = "invalidFileDescriptor"; break;
    case -2: error = "nullOutput"; break;
    case -3: error = "sourceOpenFailed"; break;
    case -4: error = "invalidPfs0"; break;
    case -5: error = "invalidXci"; break;
    case -6: error = "unsupportedPackageFormat"; break;
    case -7: error = "sourceChanged"; break;
    case -8: error = "packageReadFailed"; break;
    default: error = "unknownRustPackageError"; break;
    }

    std::ostringstream json;
    json << "{\"ok\":" << (ok ? "true" : "false")
         << ",\"status\":" << status
         << ",\"stage\":\"rustPackageReadAt\""
         << ",\"error\":\"" << error << "\""
         << ",\"format\":\"" << format << "\""
         << ",\"sourceBytes\":" << report.source_size_bytes
         << ",\"entryCount\":" << report.entry_count
         << ",\"ncaCount\":" << report.nca_count
         << ",\"dataRegionSize\":" << report.data_region_size_bytes
         << ",\"rootPartitionCount\":" << report.root_partition_count
         << ",\"secureEntryCount\":" << report.secure_entry_count
         << ",\"secureNcaCount\":" << report.secure_nca_count
         << ",\"rootPartitionHashesVerified\":" << report.root_hashes_verified
         << ",\"secureEntryHashesVerified\":" << report.secure_hashes_verified
         << ",\"rootPartitionHashBytesVerified\":" << report.root_hash_bytes_verified
         << ",\"secureHashBytesVerified\":" << report.secure_hash_bytes_verified
         << ",\"metadataOnly\":true"
         << ",\"cardHeaderSignatureVerified\":false"
         << ",\"ncaDecryptionVerified\":false"
         << ",\"titleLaunchPerformed\":false}";
    return makeString(env, json.str());
}
