#pragma once

#include "switch_pfs0_reader.h"

#include <cstdint>

namespace peanuts::content {

// Owns a duplicate of a seekable POSIX file descriptor. Reads use pread(), so
// they never modify or depend on the descriptor's shared file position.
// Device/inode/size/mtime/ctime must remain stable while package bytes are used.
class FileDescriptorByteSource final : public ReadOnlyByteSource {
public:
    explicit FileDescriptorByteSource(int fileDescriptor);
    ~FileDescriptorByteSource() override;

    FileDescriptorByteSource(const FileDescriptorByteSource&) = delete;
    FileDescriptorByteSource& operator=(const FileDescriptorByteSource&) = delete;
    FileDescriptorByteSource(FileDescriptorByteSource&& other) noexcept;
    FileDescriptorByteSource& operator=(FileDescriptorByteSource&& other) noexcept;

    bool isValid() const { return fileDescriptor_ >= 0 && snapshotMatches(); }
    uint64_t size() const override;
    bool readAt(uint64_t offset, uint8_t* destination, size_t size) const override;

private:
    bool snapshotMatches() const;
    void close() noexcept;

    int fileDescriptor_ = -1;
    uint64_t device_ = 0;
    uint64_t inode_ = 0;
    uint64_t sizeSnapshot_ = 0;
    int64_t modifiedSeconds_ = 0;
    int64_t modifiedNanoseconds_ = 0;
    int64_t changedSeconds_ = 0;
    int64_t changedNanoseconds_ = 0;
};

} // namespace peanuts::content
