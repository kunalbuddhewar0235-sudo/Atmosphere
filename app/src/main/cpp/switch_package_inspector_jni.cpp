#include "switch_pfs0_file_source.h"
#include "switch_pfs0_reader.h"
#include "switch_nca_header_region.h"
#include "switch_nca_header_crypto.h"
#include "switch_nca_header_signature.h"
#include "switch_nca_section_integrity.h"
#include "switch_xci_reader.h"
#include "json_escape.h"

#include <jni.h>
#include <algorithm>
#include <array>
#include <cstdint>
#include <limits>
#include <memory>
#include <sstream>
#include <string>
#include <vector>

namespace {
using peanuts::util::jsonQuoteUtf8;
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

struct FirstNcaSelection {
    // Entry views are zero-copy and must not outlive their owning archive.
    peanuts::content::Pfs0Archive pfs0Archive;
    peanuts::content::XciReader xciReader;
    std::unique_ptr<peanuts::content::ReadOnlyByteSource> ncaSource;
    std::string format;
    std::string entryName;
    uint64_t entrySize = 0;
    std::string errorStage;
    std::string error;

    bool ok() const { return ncaSource != nullptr && ncaSource->isStable(); }
};

bool selectFirstNca(const peanuts::content::ReadOnlyByteSource& package,
                    FirstNcaSelection& selection) {
    std::array<uint8_t, 4> magic{};
    if (!package.readAt(0, magic.data(), magic.size())) {
        selection.errorStage = "packageHeader";
        selection.error = "headerReadFailed";
        return false;
    }

    if (magic[0] == 'P' && magic[1] == 'F' &&
        magic[2] == 'S' && magic[3] == '0') {
        const auto parsed = selection.pfs0Archive.parse(package);
        if (!parsed.ok()) {
            selection.errorStage = "pfs0Parse";
            selection.error = pfs0ErrorName(parsed.error);
            return false;
        }
        for (const auto& entry : selection.pfs0Archive.entries()) {
            if (entry.size != 0 && entry.name.size() >= 4u &&
                entry.name.compare(entry.name.size() - 4u, 4u, ".nca") == 0) {
                selection.entryName = entry.name;
                selection.entrySize = entry.size;
                break;
            }
        }
        if (selection.entryName.empty()) {
            selection.errorStage = "ncaEntry";
            selection.error = "noNonEmptyNcaEntry";
            return false;
        }
        selection.ncaSource = std::make_unique<peanuts::content::Pfs0EntryByteSource>(
            selection.pfs0Archive, package, selection.entryName);
        selection.format = "PFS0";
    } else {
        const auto parsed = selection.xciReader.parse(package);
        if (!parsed.ok()) {
            selection.errorStage = "xciParse";
            selection.error = xciErrorName(parsed.error);
            return false;
        }
        for (const auto& entry : selection.xciReader.secureArchive().entries()) {
            if (entry.size != 0 && entry.name.size() >= 4u &&
                entry.name.compare(entry.name.size() - 4u, 4u, ".nca") == 0) {
                selection.entryName = entry.name;
                selection.entrySize = entry.size;
                break;
            }
        }
        if (selection.entryName.empty()) {
            selection.errorStage = "ncaEntry";
            selection.error = "noNonEmptyNcaEntryInSecurePartition";
            return false;
        }
        selection.ncaSource =
            selection.xciReader.openSecureEntrySource(selection.entryName);
        selection.format = "XCI";
    }

    if (!selection.ncaSource || !selection.ncaSource->isStable() ||
        selection.ncaSource->size() != selection.entrySize) {
        selection.ncaSource.reset();
        selection.errorStage = "ncaEntry";
        selection.error = "entrySourceInvalid";
        return false;
    }
    return true;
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
        peanuts::content::NcaHeaderKeyParser::clearKey(data, size);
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
           error == Error::UnsupportedStorageTransform;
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
    JNIEnv* env, jobject, jint fileDescriptor) {
    try {
        peanuts::content::FileDescriptorByteSource source(fileDescriptor);
        if (!source.isValid())
            return makeString(env,
                "{\"ok\":false,\"stage\":\"fdSource\",\"error\":\"invalidOrNonRegularFileDescriptor\"}");

        FirstNcaSelection selection;
        if (!selectFirstNca(source, selection)) {
            std::ostringstream failure;
            failure << "{\"ok\":false,\"stage\":"
                    << jsonQuoteUtf8(selection.errorStage)
                    << ",\"error\":" << jsonQuoteUtf8(selection.error) << '}';
            return makeString(env, failure.str());
        }
        const auto& ncaSource = *selection.ncaSource;

        constexpr size_t kHeaderRegionBytes =
            peanuts::content::NcaHeaderRegionReader::kEncryptedRegionSize;
        std::array<uint8_t, kHeaderRegionBytes> encryptedHeaderRegion{};
        const auto readResult =
            peanuts::content::NcaHeaderRegionReader::readEncryptedRegion(
                ncaSource, encryptedHeaderRegion.data(), encryptedHeaderRegion.size());
        if (!readResult.ok()) {
            const char* error = "unknown";
            using Error = peanuts::content::NcaHeaderRegionError;
            switch (readResult.error) {
            case Error::None: error = "none"; break;
            case Error::InvalidDestination: error = "invalidDestination"; break;
            case Error::BufferTooSmall: error = "bufferTooSmall"; break;
            case Error::EntryTooSmall: error = "entryTooSmallForNcaHeaderRegion"; break;
            case Error::SourceChanged: error = "sourceChanged"; break;
            case Error::ReadFailed: error = "headerRegionReadFailed"; break;
            }
            std::ostringstream failure;
            failure << "{\"ok\":false,\"stage\":\"ncaHeaderRegion\",\"error\":"
                    << jsonQuoteUtf8(error) << '}';
            return makeString(env, failure.str());
        }

        // Switchbrew documents the first 0xC00 bytes as an encrypted region:
        // 0x400-byte main header followed by four 0x200-byte section headers.
        // The magic at 0x200 is consequently not expected in raw ciphertext.
        const bool rawMagicVisible =
            encryptedHeaderRegion[0x200] == 'N' &&
            encryptedHeaderRegion[0x201] == 'C' &&
            encryptedHeaderRegion[0x202] == 'A' &&
            (encryptedHeaderRegion[0x203] == '0' ||
             encryptedHeaderRegion[0x203] == '1' ||
             encryptedHeaderRegion[0x203] == '2' ||
             encryptedHeaderRegion[0x203] == '3');

        std::ostringstream report;
        report << "{\"ok\":true,\"format\":" << jsonQuoteUtf8(selection.format)
               << ",\"entryName\":" << jsonQuoteUtf8(selection.entryName)
               << ",\"entrySize\":" << selection.entrySize
               << ",\"encryptedHeaderRegionBytesRead\":" << readResult.bytesRead
               << ",\"encryptedHeaderRegionSize\":" << kHeaderRegionBytes
               << ",\"rawMagicVisible\":" << (rawMagicVisible ? "true" : "false")
               << ",\"note\":\"Encrypted NCA header region read only; no AES-XTS decryption, signature or integrity verification, CNMT parsing, ExeFS extraction or title launch was performed.\"}";
        return makeString(env, report.str());
    } catch (...) {
        return makeString(env,
            "{\"ok\":false,\"stage\":\"ncaHeaderRegionJNI\",\"error\":\"nativeException\"}");
    }
}


extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_decryptFirstNcaHeaderRegion(
    JNIEnv* env, jobject, jint packageFileDescriptor, jint prodKeysFileDescriptor) {
    using namespace peanuts::content;
    try {
        FileDescriptorByteSource packageSource(packageFileDescriptor);
        if (!packageSource.isValid())
            return makeString(env,
                "{\"ok\":false,\"stage\":\"packageFd\",\"error\":\"invalidOrNonRegularFileDescriptor\"}");

        FileDescriptorByteSource keysSource(prodKeysFileDescriptor);
        if (!keysSource.isValid())
            return makeString(env,
                "{\"ok\":false,\"stage\":\"prodKeysFd\",\"error\":\"invalidOrNonRegularFileDescriptor\"}");

        const uint64_t keysSize = keysSource.size();
        if (keysSize == 0 || keysSize > NcaHeaderKeyParser::kMaximumProdKeysBytes)
            return makeString(env,
                "{\"ok\":false,\"stage\":\"prodKeysRead\",\"error\":\"fileSizeOutOfBounds\"}");

        std::vector<uint8_t> keysText(static_cast<size_t>(keysSize));
        ScopedBufferWipe keysTextWipe{keysText.data(), keysText.size()};
        if (!keysSource.readAt(0, keysText.data(), keysText.size()))
            return makeString(env,
                "{\"ok\":false,\"stage\":\"prodKeysRead\",\"error\":\"readFailed\"}");

        std::array<uint8_t, NcaHeaderKeyParser::kHeaderKeyBytes> headerKey{};
        ScopedBufferWipe headerKeyWipe{headerKey.data(), headerKey.size()};
        const auto keyResult = NcaHeaderKeyParser::parseProdKeys(
            keysText.data(), keysText.size(), headerKey.data(), headerKey.size());
        // prod.keys can contain additional secret material. Clear its in-memory
        // copy immediately after parsing the one required header_key value.
        NcaHeaderKeyParser::clearKey(keysText.data(), keysText.size());
        if (!keyResult.ok()) {
            const char* error = "unknown";
            switch (keyResult.error) {
            case NcaHeaderKeyParseError::None: error = "none"; break;
            case NcaHeaderKeyParseError::InvalidInput: error = "invalidInput"; break;
            case NcaHeaderKeyParseError::InputTooLarge: error = "fileTooLarge"; break;
            case NcaHeaderKeyParseError::MissingHeaderKey: error = "headerKeyMissing"; break;
            case NcaHeaderKeyParseError::DuplicateHeaderKey: error = "duplicateHeaderKey"; break;
            case NcaHeaderKeyParseError::InvalidHeaderKeyHex: error = "invalidHeaderKeyHex"; break;
            }
            std::ostringstream failure;
            failure << "{\"ok\":false,\"stage\":\"prodKeysParse\",\"error\":"
                    << jsonQuoteUtf8(error) << '}';
            return makeString(env, failure.str());
        }

        FirstNcaSelection selection;
        if (!selectFirstNca(packageSource, selection)) {
            std::ostringstream failure;
            failure << "{\"ok\":false,\"stage\":"
                    << jsonQuoteUtf8(selection.errorStage)
                    << ",\"error\":" << jsonQuoteUtf8(selection.error) << '}';
            return makeString(env, failure.str());
        }
        const auto& ncaSource = *selection.ncaSource;

        std::array<uint8_t, NcaHeaderRegionReader::kEncryptedRegionSize> encrypted{};
        const auto readResult = NcaHeaderRegionReader::readEncryptedRegion(
            ncaSource, encrypted.data(), encrypted.size());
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
            selection.entrySize, plaintext.data(), plaintext.size(), metadata);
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

        // The decrypted header has already authenticated each present FsHeader
        // through its stored SHA-256 digest. Verify section data only for the
        // currently supported plain HierarchicalSha256Hash storage format.
        std::ostringstream sectionIntegrityReport;
        sectionIntegrityReport << '[';
        size_t sectionIntegrityCount = 0;
        size_t sectionIntegrityVerifiedCount = 0;
        size_t sectionIntegrityUnsupportedCount = 0;
        size_t sectionIntegrityFailedCount = 0;
        for (size_t i = 0; i < metadata.fileSystems.size(); ++i) {
            const auto& fsInfo = metadata.fileSystems[i];
            if (fsInfo.startSector == 0 && fsInfo.endSector == 0)
                continue;

            const uint8_t* const fsHeader =
                plaintext.data() + 0x400u +
                i * NcaSectionIntegrityVerifier::kFsHeaderSize;
            const auto result =
                NcaSectionIntegrityVerifier::verifyHierarchicalSha256(
                    fsHeader, NcaSectionIntegrityVerifier::kFsHeaderSize,
                    fsInfo, ncaSource.size(), readNcaEntryExact, &ncaSource);
            if (!ncaSource.isStable()) {
                return makeString(env,
                    "{\"ok\":false,\"stage\":\"ncaSectionIntegrity\",\"error\":\"sourceChanged\"}");
            }

            const bool verified = result.ok();
            const bool unsupported =
                isUnsupportedNcaSectionIntegrityError(result.error);
            if (verified) ++sectionIntegrityVerifiedCount;
            else if (unsupported) ++sectionIntegrityUnsupportedCount;
            else ++sectionIntegrityFailedCount;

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
            sectionIntegrityReport << '}';
        }
        sectionIntegrityReport << ']';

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
        report << "{\"ok\":true,\"format\":" << jsonQuoteUtf8(selection.format)
               << ",\"entryName\":" << jsonQuoteUtf8(selection.entryName)
               << ",\"entrySize\":" << selection.entrySize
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
               << ",\"rightsId\":" << jsonQuoteUtf8(hexBytes(metadata.rightsId.data(), metadata.rightsId.size()))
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
               << ",\"cnmtParsed\":false"
               << ",\"exefsExtracted\":false"
               << ",\"titleLaunched\":false"
               << ",\"note\":\"AES-XTS header decryption and structural main-header parsing passed. Every present 0x200-byte FsHeader matched its stored SHA-256 digest. Each present section is reported as verified, unsupported or failed; only unencrypted HierarchicalSha256Hash data is currently supported. Production RSA-PSS Sign1 status is reported separately; Sign2, CNMT, rights processing, ExeFS/RomFS extraction and title launch remain unimplemented. The selected header_key was read in memory and not persisted by the app.\"}";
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
    JNIEnv* env, jobject, jint fileDescriptor) {
    using namespace peanuts::content;
    try {
        FileDescriptorByteSource source(fileDescriptor);
        if (!source.isValid())
            return makeString(env,
                "{\\"ok\\":false,\\"stage\\":\\"fdSource\\",\\"error\\":\\"invalidOrNonRegularFileDescriptor\\"}");

        std::array<uint8_t, 4> magic{};
        if (!source.readAt(0, magic.data(), magic.size()))
            return makeString(env,
                "{\\"ok\\":false,\\"stage\\":\\"packageHeader\\",\\"error\\":\\"headerReadFailed\\"}");

        // NSP is PFS0 at byte zero. Delegate to the established metadata
        // reader so its same-source and range-validation behavior is unchanged.
        if (magic[0] == 'P' && magic[1] == 'F' &&
            magic[2] == 'S' && magic[3] == '0') {
            return Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_inspectPfs0FileDescriptor(
                env, nullptr, fileDescriptor);
        }

        XciReader reader;
        const auto result = reader.parse(source);
        if (!result.ok()) {
            std::ostringstream failure;
            failure << "{\\"ok\\":false,\\"format\\":\\"XCI\\",\\"stage\\":\\"xciInspect\\",\\"error\\":"
                    << peanuts::util::jsonQuoteUtf8(xciErrorName(result.error)) << '}';
            return makeString(env, failure.str());
        }

        constexpr size_t kMaximumReportedEntries = 24;
        const auto& rootEntries = reader.rootArchive().entries();
        const auto& secureEntries = reader.secureArchive().entries();
        std::ostringstream report;
        report << "{\\"ok\\":true,\\"format\\":\\"XCI\\",\\"packageId\\":"
               << peanuts::util::jsonQuoteUtf8(reader.packageIdHex())
               << ",\\"rootHfs0Offset\\":" << reader.rootHfs0Offset()
               << ",\\"rootHfs0HeaderSize\\":" << reader.rootHeaderSize()
               << ",\\"rootHeaderHashVerified\\":true"
               << ",\\"rootPartitionCount\\":" << result.rootPartitionCount
               << ",\\"rootPartitionHashesVerified\\":" << result.rootPartitionHashesVerified
               << ",\\"rootPartitionHashBytesVerified\\":" << result.rootPartitionHashBytesVerified
               << ",\\"rootPartitions\\":[";
        for (size_t i = 0; i < rootEntries.size(); ++i) {
            if (i != 0) report << ',';
            const auto& entry = rootEntries[i];
            report << "{\\"name\\":" << peanuts::util::jsonQuoteUtf8(entry.name)
                   << ",\\"offset\\":" << entry.offset
                   << ",\\"size\\":" << entry.size
                   << ",\\"hashedSize\\":" << entry.hashedSize << '}';
        }
        const size_t reportedSecureEntries =
            secureEntries.size() < kMaximumReportedEntries
                ? secureEntries.size() : kMaximumReportedEntries;
        report << "],\\"securePartitionHashVerified\\":true"
               << ",\\"secureEntryCount\\":" << result.secureEntryCount
               << ",\\"secureNcaCount\\":" << result.secureNcaCount
               << ",\\"secureEntryHashesVerified\\":"
               << result.secureEntryHashesVerified
               << ",\\"secureHashBytesVerified\\":"
               << result.secureHashBytesVerified
               << ",\\"secureEntries\\":[";
        size_t emitted = 0;
        for (const auto& entry : secureEntries) {
            if (emitted >= reportedSecureEntries) break;
            if (emitted++ != 0) report << ',';
            report << "{\\"name\\":" << peanuts::util::jsonQuoteUtf8(entry.name)
                   << ",\\"size\\":" << entry.size
                   << ",\\"hashedSize\\":" << entry.hashedSize
                   << ",\\"hashVerified\\":true}";
        }
        report << "],\\"secureEntriesTruncated\\":"
               << (secureEntries.size() > reportedSecureEntries ? "true" : "false")
               << ",\\"cardHeaderSignatureVerified\\":false"
               << ",\\"cnmtParsed\\":false,\\"ncaDecrypted\\":false"
               << ",\\"exefsExtracted\\":false,\\"titleLaunched\\":false"
               << ",\\"note\\":\\"XCI CardHeader magic and root HFS0 SHA-256 were validated; the secure HFS0 partition and each declared secure-entry prefix hash passed. The RSA CardHeader signature, NCA content decryption, rights processing, CNMT/ExeFS extraction and title launch are separate unfinished stages.\\"}";
        return makeString(env, report.str());
    } catch (...) {
        return makeString(env,
            "{\\"ok\\":false,\\"stage\\":\\"xciJNI\\",\\"error\\":\\"nativeException\\"}");
    }
}
