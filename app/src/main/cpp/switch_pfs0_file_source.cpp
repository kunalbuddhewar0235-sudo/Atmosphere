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
}

FileDescriptorByteSource::~FileDescriptorByteSource() {
    close();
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
    : fileDescriptor_(other.fileDescriptor_) {
    other.fileDescriptor_ = -1;
}

FileDescriptorByteSource& FileDescriptorByteSource::operator=(
    FileDescriptorByteSource&& other) noexcept {
    if (this == &other) return *this;
    close();
    fileDescriptor_ = other.fileDescriptor_;
    other.fileDescriptor_ = -1;
    other.size_ = 0;
    return *this;
}

void FileDescriptorByteSource::close() noexcept {
    if (fileDescriptor_ >= 0) {
        ::close(fileDescriptor_);
        fileDescriptor_ = -1;
    }
}

bool FileDescriptorByteSource::readAt(
    uint64_t offset, uint8_t* destination, size_t size) const {
    if (fileDescriptor_ < 0 || (size != 0 && destination == nullptr))
        return false;
    // Query the current backing-file size for every read. A duplicated
    // descriptor shares the file contents, not a frozen size snapshot.
    const uint64_t currentSize = this->size();
    if (offset > currentSize ||
        static_cast<uint64_t>(size) > currentSize - offset)
        return false;
    if (size == 0) return true;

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
    return true;
}

} // namespace peanuts::content
