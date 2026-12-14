#include "switch_pfs0_file_source.h"

#include <cerrno>
#include <limits>
#include <sys/stat.h>
#include <sys/types.h>
#include <unistd.h>
#include <utility>

namespace peanuts::content {

FileDescriptorByteSource::FileDescriptorByteSource(int fileDescriptor) {
    if (fileDescriptor < 0) return;

    const int duplicate = ::dup(fileDescriptor);
    if (duplicate < 0) return;

    struct stat metadata {};
    if (::fstat(duplicate, &metadata) != 0 || metadata.st_size < 0) {
        ::close(duplicate);
        return;
    }

    fileDescriptor_ = duplicate;
    snapshotDevice_ = static_cast<uint64_t>(metadata.st_dev);
    snapshotInode_ = static_cast<uint64_t>(metadata.st_ino);
    snapshotSize_ = static_cast<uint64_t>(metadata.st_size);
    snapshotMtimeSeconds_ = static_cast<int64_t>(metadata.st_mtim.tv_sec);
    snapshotMtimeNanoseconds_ = static_cast<int64_t>(metadata.st_mtim.tv_nsec);
    snapshotCtimeSeconds_ = static_cast<int64_t>(metadata.st_ctim.tv_sec);
    snapshotCtimeNanoseconds_ = static_cast<int64_t>(metadata.st_ctim.tv_nsec);
    snapshotValid_ = true;
}

FileDescriptorByteSource::~FileDescriptorByteSource() {
    close();
}

bool FileDescriptorByteSource::isStable() const {
    if (fileDescriptor_ < 0 || !snapshotValid_) return false;
    struct stat metadata {};
    if (::fstat(fileDescriptor_, &metadata) != 0 || metadata.st_size < 0)
        return false;
    return static_cast<uint64_t>(metadata.st_dev) == snapshotDevice_ &&
           static_cast<uint64_t>(metadata.st_ino) == snapshotInode_ &&
           static_cast<uint64_t>(metadata.st_size) == snapshotSize_ &&
           static_cast<int64_t>(metadata.st_mtim.tv_sec) == snapshotMtimeSeconds_ &&
           static_cast<int64_t>(metadata.st_mtim.tv_nsec) == snapshotMtimeNanoseconds_ &&
           static_cast<int64_t>(metadata.st_ctim.tv_sec) == snapshotCtimeSeconds_ &&
           static_cast<int64_t>(metadata.st_ctim.tv_nsec) == snapshotCtimeNanoseconds_;
}

uint64_t FileDescriptorByteSource::size() const {
    if (fileDescriptor_ < 0) return 0;
    struct stat metadata {};
    if (::fstat(fileDescriptor_, &metadata) != 0 || metadata.st_size < 0)
        return 0;
    return static_cast<uint64_t>(metadata.st_size);
}

FileDescriptorByteSource::FileDescriptorByteSource(
    FileDescriptorByteSource&& other) noexcept
    : fileDescriptor_(other.fileDescriptor_),
      snapshotDevice_(other.snapshotDevice_),
      snapshotInode_(other.snapshotInode_),
      snapshotSize_(other.snapshotSize_),
      snapshotMtimeSeconds_(other.snapshotMtimeSeconds_),
      snapshotMtimeNanoseconds_(other.snapshotMtimeNanoseconds_),
      snapshotCtimeSeconds_(other.snapshotCtimeSeconds_),
      snapshotCtimeNanoseconds_(other.snapshotCtimeNanoseconds_),
      snapshotValid_(other.snapshotValid_) {
    other.fileDescriptor_ = -1;
    other.snapshotValid_ = false;
}

FileDescriptorByteSource& FileDescriptorByteSource::operator=(
    FileDescriptorByteSource&& other) noexcept {
    if (this == &other) return *this;
    close();
    fileDescriptor_ = other.fileDescriptor_;
    snapshotDevice_ = other.snapshotDevice_;
    snapshotInode_ = other.snapshotInode_;
    snapshotSize_ = other.snapshotSize_;
    snapshotMtimeSeconds_ = other.snapshotMtimeSeconds_;
    snapshotMtimeNanoseconds_ = other.snapshotMtimeNanoseconds_;
    snapshotCtimeSeconds_ = other.snapshotCtimeSeconds_;
    snapshotCtimeNanoseconds_ = other.snapshotCtimeNanoseconds_;
    snapshotValid_ = other.snapshotValid_;
    other.fileDescriptor_ = -1;
    other.snapshotValid_ = false;
    return *this;
}

void FileDescriptorByteSource::close() noexcept {
    if (fileDescriptor_ >= 0) {
        ::close(fileDescriptor_);
        fileDescriptor_ = -1;
    }
    snapshotValid_ = false;
}

bool FileDescriptorByteSource::readAt(
    uint64_t offset, uint8_t* destination, size_t size) const {
    if (!isStable() || (size != 0 && destination == nullptr))
        return false;
    // Keep zero-length reads within the current file. For non-empty reads,
    // let pread() report EOF/short reads rather than issuing an extra fstat()
    // for every PFS0 streaming chunk. PFS0 checks size before and after reads
    // and classifies a concurrent size change as SourceChanged.
    if (size == 0) return offset <= this->size();

    constexpr uint64_t kMaximumOffset =
        static_cast<uint64_t>(std::numeric_limits<off_t>::max());
    if (offset > kMaximumOffset ||
        static_cast<uint64_t>(size - 1) > kMaximumOffset - offset)
        return false;

    size_t completed = 0;
    while (completed < size) {
        const uint64_t currentOffset = offset + completed;
        const ssize_t count = ::pread(
            fileDescriptor_, destination + completed, size - completed,
            static_cast<off_t>(currentOffset));
        if (count < 0) {
            if (errno == EINTR) continue;
            return false;
        }
        if (count == 0) return false;
        completed += static_cast<size_t>(count);
    }
    return isStable();
}

} // namespace peanuts::content
