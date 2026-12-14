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
    // readAt() is implemented with pread(), which requires a seekable regular\n    // file. SAF providers may return pipes/sockets for streamed documents; do\n    // not mark those descriptors valid and defer the failure to PFS0 parsing.\n    if (::fstat(duplicate, &metadata) != 0 || metadata.st_size < 0 ||\n        !S_ISREG(metadata.st_mode)) {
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
    return true;
}

} // namespace peanuts::content
