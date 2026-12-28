#pragma once

#include "switch_pfs0_reader.h"

namespace peanuts::content {

// Owns a duplicate of a seekable POSIX file descriptor. Reads use pread(), so
// they never modify or depend on the descriptor's shared file position.
// The underlying file must remain immutable for the lifetime of this source.
class FileDescriptorByteSource final : public ReadOnlyByteSource {
public:
    // rangeLength == UINT64_MAX means "to end of the backing file".
    explicit FileDescriptorByteSource(
        int fileDescriptor,
        uint64_t startOffset = 0,
        uint64_t rangeLength = static_cast<uint64_t>(-1));
    ~FileDescriptorByteSource() override;

    FileDescriptorByteSource(const FileDescriptorByteSource&) = delete;
    FileDescriptorByteSource& operator=(const FileDescriptorByteSource&) = delete;
    FileDescriptorByteSource(FileDescriptorByteSource&& other) noexcept;
    FileDescriptorByteSource& operator=(FileDescriptorByteSource&& other) noexcept;

    bool isValid() const { return fileDescriptor_ >= 0; }
    uint64_t size() const override;
    bool readAt(uint64_t offset, uint8_t* destination, size_t size) const override;
    bool isStable() const override;

private:
    void close() noexcept;

    int fileDescriptor_ = -1;
    uint64_t device_ = 0;
    uint64_t inode_ = 0;
    int64_t originalSize_ = -1;
    uint64_t startOffset_ = 0;
    uint64_t logicalSize_ = 0;
    int64_t modificationSeconds_ = 0;
    int64_t modificationNanoseconds_ = 0;
    int64_t changeSeconds_ = 0;
    int64_t changeNanoseconds_ = 0;
};

} // namespace peanuts::content
