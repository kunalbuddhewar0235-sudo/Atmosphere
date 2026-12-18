#include "switch_package_nca_source.h"

#include <array>
#include <new>

namespace peanuts::content {

bool SwitchPackageNcaSource::isNcaName(const std::string& name) {
    return name.size() >= 4u &&
           name.compare(name.size() - 4u, 4u, ".nca") == 0;
}

SwitchPackageNcaSourceResult SwitchPackageNcaSource::open(
    const ReadOnlyByteSource& package) {
    // Clear old views before rebinding. The entry wrapper may point into either
    // archive below, so destroy it before replacing archive metadata.
    entrySource_.reset();
    pfs0Archive_ = Pfs0Archive{};
    xciReader_ = XciReader{};
    format_.clear();
    entryName_.clear();
    entrySize_ = 0;

    if (!package.isStable())
        return {SwitchPackageNcaSourceError::SourceChanged};

    std::array<uint8_t, 4> magic{};
    if (!package.readAt(0, magic.data(), magic.size())) {
        return {!package.isStable()
            ? SwitchPackageNcaSourceError::SourceChanged
            : SwitchPackageNcaSourceError::HeaderReadFailed};
    }
    if (!package.isStable())
        return {SwitchPackageNcaSourceError::SourceChanged};

    try {
        if (magic == std::array<uint8_t, 4>{'P', 'F', 'S', '0'}) {
            const auto parsed = pfs0Archive_.parse(package);
            if (!parsed.ok()) {
                return {parsed.error == Pfs0Error::SourceChanged
                    ? SwitchPackageNcaSourceError::SourceChanged
                    : SwitchPackageNcaSourceError::Pfs0ParseFailed,
                    parsed.error};
            }

            const Pfs0Entry* selected = nullptr;
            for (const auto& entry : pfs0Archive_.entries()) {
                if (entry.size != 0 && isNcaName(entry.name)) {
                    selected = &entry;
                    break;
                }
            }
            if (!selected)
                return {SwitchPackageNcaSourceError::NoNonEmptyNcaEntry};

            entrySource_ = std::make_unique<Pfs0EntryByteSource>(
                pfs0Archive_, package, selected->name);
            format_ = "PFS0";
            entryName_ = selected->name;
            entrySize_ = selected->size;
        } else {
            constexpr uint64_t cardMagicOffset = XciReader::kCardHeaderOffset + 0x100u;
            std::array<uint8_t, 4> cardMagic{};
            if (package.size() < cardMagicOffset + cardMagic.size())
                return {SwitchPackageNcaSourceError::UnsupportedPackageFormat};
            if (!package.readAt(cardMagicOffset, cardMagic.data(), cardMagic.size())) {
                return {!package.isStable()
                    ? SwitchPackageNcaSourceError::SourceChanged
                    : SwitchPackageNcaSourceError::HeaderReadFailed};
            }
            if (cardMagic != std::array<uint8_t, 4>{'H', 'E', 'A', 'D'})
                return {SwitchPackageNcaSourceError::UnsupportedPackageFormat};

            const auto parsed = xciReader_.parse(package);
            if (!parsed.ok()) {
                return {parsed.error == XciError::SourceChanged
                    ? SwitchPackageNcaSourceError::SourceChanged
                    : SwitchPackageNcaSourceError::XciParseFailed,
                    Pfs0Error::None, parsed.error};
            }

            const ReadOnlyByteSource* const secureSource =
                xciReader_.securePartitionSource();
            if (!secureSource || !secureSource->isStable())
                return {SwitchPackageNcaSourceError::SourceChanged};

            const Hfs0Entry* selected = nullptr;
            for (const auto& entry : xciReader_.secureArchive().entries()) {
                if (entry.size != 0 && isNcaName(entry.name)) {
                    selected = &entry;
                    break;
                }
            }
            if (!selected)
                return {SwitchPackageNcaSourceError::NoNonEmptyNcaEntry};

            entrySource_ = std::make_unique<Hfs0EntryByteSource>(
                xciReader_.secureArchive(), *secureSource, selected->name);
            format_ = "XCI";
            entryName_ = selected->name;
            entrySize_ = selected->size;
        }
    } catch (const std::bad_alloc&) {
        entrySource_.reset();
        format_.clear();
        entryName_.clear();
        entrySize_ = 0;
        return {SwitchPackageNcaSourceError::AllocationFailure};
    }

    if (!package.isStable()) {
        entrySource_.reset();
        format_.clear();
        entryName_.clear();
        entrySize_ = 0;
        return {SwitchPackageNcaSourceError::SourceChanged};
    }
    if (!isValid()) {
        entrySource_.reset();
        format_.clear();
        entryName_.clear();
        entrySize_ = 0;
        return {SwitchPackageNcaSourceError::EntrySourceInvalid};
    }
    return {};
}

} // namespace peanuts::content
