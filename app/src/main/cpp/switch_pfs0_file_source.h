#pragma once

#include "switch_pfs0_reader.h"

namespace peanuts::content {

// Owns a duplicate of a seekable POSIX file descriptor. Reads use pread(), so
// they never modify or depend on the descriptor's shared file position.
// The underlying file must remain immutable for the lifetime of this source.
class FileDescriptorByteSource final : public ReadOnlyByteSource {
public:
    explicit FileDescriptorByteSource(int fileDescriptor);
    ~FileDescriptorByteSource() override;

    FileDescriptorByteSource(const FileDescriptorByteSource&) = delete;
    FileDescriptorByteSource& operator=(const FileDescriptorByteSource&) = delete;
    FileDescriptorByteSource(FileDescriptorByteSource&& other) noexcept;
    FileDescriptorByteSource& operator=(FileDescriptorByteSource&& other) noexcept;

    bool isValid() const { return fileDescriptor_ >= 0; }
    uint64_t size() const override;
    bool isStable() const override;
    bool readAt(uint64_t offset, uint8_t* destination, size_t size) const override;

private:
    void close() noexcept;

    int fileDescriptor_ = -1;
    uint64_t snapshotDevice_ = 0;
    uint64_t snapshotInode_ = 0;
    uint64_t snapshotSize_ = 0;
    int64_t snapshotMtimeSeconds_ = 0;
    int64_t snapshotMtimeNanoseconds_ = 0;
    int64_t snapshotCtimeSeconds_ = 0;
    int64_t snapshotCtimeNanoseconds_ = 0;
    bool snapshotValid_ = false;
};

} // namespace peanuts::content
