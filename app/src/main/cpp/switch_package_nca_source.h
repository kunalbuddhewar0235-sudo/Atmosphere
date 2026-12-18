#pragma once

#include "switch_hfs0_reader.h"
#include "switch_pfs0_reader.h"
#include "switch_xci_reader.h"

#include <cstdint>
#include <memory>
#include <string>
#include <vector>

namespace peanuts::content {

enum class SwitchPackageNcaSourceError : uint8_t {
    None,
    SourceChanged,
    HeaderReadFailed,
    UnsupportedPackageFormat,
    Pfs0ParseFailed,
    XciParseFailed,
    NoNonEmptyNcaEntry,
    EntrySourceInvalid,
    AllocationFailure,
};

struct SwitchPackageNcaEntryInfo {
    std::string name;
    uint64_t size = 0;
    bool isContentMetaNca = false; // Conventional .cnmt.nca suffix; header type still must be checked.
};

struct SwitchPackageNcaSourceResult {
    SwitchPackageNcaSourceError error = SwitchPackageNcaSourceError::None;
    Pfs0Error pfs0Error = Pfs0Error::None;
    XciError xciError = XciError::None;

    bool ok() const { return error == SwitchPackageNcaSourceError::None; }
};

// Resolves the first non-empty .nca in an NSP/PFS0 data region or an XCI's
// hash-verified secure HFS0 partition. The returned view is zero-copy and
// remains valid only while this resolver and its package source remain alive.
class SwitchPackageNcaSource {
public:
    SwitchPackageNcaSource() = default;
    SwitchPackageNcaSource(const SwitchPackageNcaSource&) = delete;
    SwitchPackageNcaSource& operator=(const SwitchPackageNcaSource&) = delete;
    SwitchPackageNcaSource(SwitchPackageNcaSource&&) = delete;
    SwitchPackageNcaSource& operator=(SwitchPackageNcaSource&&) = delete;

    // Parses and retains the package catalog, selecting the first NCA for
    // backwards compatibility with existing header-inspection callers.
    SwitchPackageNcaSourceResult open(const ReadOnlyByteSource& package);

    // Returns all non-empty .nca entries in package order. For XCI this is
    // restricted to the already-validated secure HFS0 partition.
    SwitchPackageNcaSourceResult enumerateNcaEntries(
        std::vector<SwitchPackageNcaEntryInfo>& output) const;

    // Rebinds the zero-copy entry view to a specific NCA in the retained
    // package catalog. The package source must outlive this resolver.
    SwitchPackageNcaSourceResult openEntry(const std::string& entryName);

    ReadOnlyByteSource* entrySource() const {
        return entrySource_.get();
    }
    const std::string& format() const { return format_; }
    const std::string& entryName() const { return entryName_; }
    uint64_t entrySize() const { return entrySize_; }
    bool isValid() const {
        return entrySource_ && entrySource_->isStable() &&
               entrySource_->size() == entrySize_;
    }

private:
    static bool isNcaName(const std::string& name);

    Pfs0Archive pfs0Archive_;
    XciReader xciReader_;
    const ReadOnlyByteSource* packageSource_ = nullptr;
    std::unique_ptr<ReadOnlyByteSource> entrySource_;
    std::string format_;
    std::string entryName_;
    uint64_t entrySize_ = 0;
};

} // namespace peanuts::content
