#include "switch_package_nca_source.h"

#include <array>
#include <new>
#include <utility>

namespace peanuts::content {
namespace {

bool hasSuffix(const std::string& value, const char* suffix) {
    const size_t suffixLength = std::char_traits<char>::length(suffix);
    return value.size() >= suffixLength &&
           value.compare(value.size() - suffixLength, suffixLength, suffix) == 0;
}

} // namespace

bool SwitchPackageNcaSource::isNcaName(const std::string& name) {
    return hasSuffix(name, ".nca");
}

SwitchPackageNcaSourceResult SwitchPackageNcaSource::open(
    const ReadOnlyByteSource& package) {
    // Clear all old views before rebinding. Entry wrappers borrow archive and
    // parent-source state, so they must be destroyed before either is reset.
    entrySource_.reset();
    packageSource_ = nullptr;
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

    if (magic == std::array<uint8_t, 4>{'P', 'F', 'S', '0'}) {
        const auto parsed = pfs0Archive_.parse(package);
        if (!parsed.ok()) {
            return {parsed.error == Pfs0Error::SourceChanged
                ? SwitchPackageNcaSourceError::SourceChanged
                : SwitchPackageNcaSourceError::Pfs0ParseFailed,
                parsed.error};
        }
        format_ = "PFS0";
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
        if (secureSource == nullptr || !secureSource->isStable())
            return {SwitchPackageNcaSourceError::SourceChanged};
        format_ = "XCI";
    }

    if (!package.isStable()) {
        format_.clear();
        return {SwitchPackageNcaSourceError::SourceChanged};
    }
    packageSource_ = &package;

    std::vector<SwitchPackageNcaEntryInfo> entries;
    const auto listed = enumerateNcaEntries(entries);
    if (!listed.ok()) return listed;
    if (entries.empty())
        return {SwitchPackageNcaSourceError::NoNonEmptyNcaEntry};

    return openEntry(entries.front().name);
}

SwitchPackageNcaSourceResult SwitchPackageNcaSource::enumerateNcaEntries(
    std::vector<SwitchPackageNcaEntryInfo>& output) const {
    output.clear();
    if (packageSource_ == nullptr || !packageSource_->isStable())
        return {SwitchPackageNcaSourceError::SourceChanged};

    try {
        if (format_ == "PFS0") {
            output.reserve(pfs0Archive_.entries().size());
            for (const auto& entry : pfs0Archive_.entries()) {
                if (entry.size == 0 || !isNcaName(entry.name)) continue;
                SwitchPackageNcaEntryInfo info{};
                info.name = entry.name;
                info.size = entry.size;
                info.isContentMetaNca = hasSuffix(entry.name, ".cnmt.nca");
                output.push_back(std::move(info));
            }
        } else if (format_ == "XCI") {
            const auto* secureSource = xciReader_.securePartitionSource();
            if (secureSource == nullptr || !secureSource->isStable())
                return {SwitchPackageNcaSourceError::SourceChanged};
            const auto& entries = xciReader_.secureArchive().entries();
            output.reserve(entries.size());
            for (const auto& entry : entries) {
                if (entry.size == 0 || !isNcaName(entry.name)) continue;
                SwitchPackageNcaEntryInfo info{};
                info.name = entry.name;
                info.size = entry.size;
                info.isContentMetaNca = hasSuffix(entry.name, ".cnmt.nca");
                output.push_back(std::move(info));
            }
        } else {
            return {SwitchPackageNcaSourceError::UnsupportedPackageFormat};
        }
    } catch (const std::bad_alloc&) {
        output.clear();
        return {SwitchPackageNcaSourceError::AllocationFailure};
    }

    if (!packageSource_->isStable()) {
        output.clear();
        return {SwitchPackageNcaSourceError::SourceChanged};
    }
    return {};
}

SwitchPackageNcaSourceResult SwitchPackageNcaSource::openEntry(
    const std::string& entryName) {
    entrySource_.reset();
    entryName_.clear();
    entrySize_ = 0;

    if (packageSource_ == nullptr || !packageSource_->isStable())
        return {SwitchPackageNcaSourceError::SourceChanged};
    if (!isNcaName(entryName))
        return {SwitchPackageNcaSourceError::NoNonEmptyNcaEntry};

    try {
        if (format_ == "PFS0") {
            const Pfs0Entry* const entry = pfs0Archive_.findEntry(entryName);
            if (entry == nullptr || entry->size == 0)
                return {SwitchPackageNcaSourceError::NoNonEmptyNcaEntry};
            auto view = std::make_unique<Pfs0EntryByteSource>(
                pfs0Archive_, *packageSource_, entryName);
            if (!view->isValid())
                return {SwitchPackageNcaSourceError::EntrySourceInvalid};
            entrySize_ = entry->size;
            entrySource_ = std::move(view);
        } else if (format_ == "XCI") {
            const auto* secureSource = xciReader_.securePartitionSource();
            if (secureSource == nullptr || !secureSource->isStable())
                return {SwitchPackageNcaSourceError::SourceChanged};
            const Hfs0Entry* const entry =
                xciReader_.secureArchive().findEntry(entryName);
            if (entry == nullptr || entry->size == 0)
                return {SwitchPackageNcaSourceError::NoNonEmptyNcaEntry};
            auto view = std::make_unique<Hfs0EntryByteSource>(
                xciReader_.secureArchive(), *secureSource, entryName);
            if (!view->isValid())
                return {SwitchPackageNcaSourceError::EntrySourceInvalid};
            entrySize_ = entry->size;
            entrySource_ = std::move(view);
        } else {
            return {SwitchPackageNcaSourceError::UnsupportedPackageFormat};
        }
    } catch (const std::bad_alloc&) {
        entrySource_.reset();
        entrySize_ = 0;
        return {SwitchPackageNcaSourceError::AllocationFailure};
    }

    if (!packageSource_->isStable() || !entrySource_->isStable()) {
        entrySource_.reset();
        entrySize_ = 0;
        return {SwitchPackageNcaSourceError::SourceChanged};
    }
    entryName_ = entryName;
    return {};
}

} // namespace peanuts::content
