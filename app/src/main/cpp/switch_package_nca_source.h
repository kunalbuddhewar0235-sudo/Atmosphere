#pragma once

#include "switch_hfs0_reader.h"
#include "switch_pfs0_reader.h"
#include "switch_xci_reader.h"

#include <cstdint>
#include <memory>
#include <string>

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

struct SwitchPackageNcaSourceResult {
    SwitchPackageNcaSourceError error = SwitchPackageNcaSourceError::None;
    Pfs0Error pfs0Error = Pfs0Error::None;
    XciError xciError = XciError::None;

    bool ok() const { return error == SwitchPackageNcaSourceError::None; }
};

// Resolves the first non-empty .nca in an NSP/PFS0 data region or an XCI's
// authenticated secure HFS0 partition. The returned view is zero-copy and
// remains valid only while this resolver and its package source remain alive.
class SwitchPackageNcaSource {
public:
    SwitchPackageNcaSource() = default;
    SwitchPackageNcaSource(const SwitchPackageNcaSource&) = delete;
    SwitchPackageNcaSource& operator=(const SwitchPackageNcaSource&) = delete;
    SwitchPackageNcaSource(SwitchPackageNcaSource&&) = delete;
    SwitchPackageNcaSource& operator=(SwitchPackageNcaSource&&) = delete;

    SwitchPackageNcaSourceResult open(const ReadOnlyByteSource& package);

    const ReadOnlyByteSource* entrySource() const {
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
    std::unique_ptr<ReadOnlyByteSource> entrySource_;
    std::string format_;
    std::string entryName_;
    uint64_t entrySize_ = 0;
};

} // namespace peanuts::content
