// Shim for _ZNSt6__ndk113__hash_memoryEPKvm (std::__ndk1::__hash_memory),
// referenced by the prebuilt Skia objects pulled in by Slint's Android
// backend but removed from modern libc++ (NDK 27 / Android 15+).
// Only in-process consistency matters (Skia hash maps), so a plain
// FNV-1a over the bytes is sufficient.
#include <cstddef>
#include <cstdint>

namespace std {
inline namespace __ndk1 {
std::size_t __hash_memory(const void* data, std::size_t len) {
    const auto* p = static_cast<const unsigned char*>(data);
    std::uint64_t h = 14695981039346656037ULL;
    for (std::size_t i = 0; i < len; ++i) {
        h ^= static_cast<std::uint64_t>(p[i]);
        h *= 1099511628211ULL;
    }
    return static_cast<std::size_t>(h);
}
} // namespace __ndk1
} // namespace std
