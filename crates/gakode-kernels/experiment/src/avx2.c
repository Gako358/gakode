#include <immintrin.h>
#include <stddef.h>
#include <stdint.h>

size_t gakode_kernels_chunks_one_range(const uint8_t *ptr, size_t len, uint8_t lo, uint8_t hi) {
    __m256i lo_v = _mm256_set1_epi8((char)lo);
    __m256i hi_v = _mm256_set1_epi8((char)hi);
    size_t total = 0;
    while (len - total >= 32) {
        __m256i data = _mm256_loadu_si256((const __m256i *)(ptr + total));
        __m256i clamped = _mm256_min_epu8(_mm256_max_epu8(data, lo_v), hi_v);
        __m256i eq = _mm256_cmpeq_epi8(clamped, data);
        unsigned mask = (unsigned)_mm256_movemask_epi8(eq);
        if (mask != 0xFFFFFFFFu) {
            break;
        }
        total += 32;
    }
    return total;
}

size_t gakode_kernels_chunks_two_ranges(
    const uint8_t *ptr,
    size_t len,
    uint8_t lo1,
    uint8_t hi1,
    uint8_t lo2,
    uint8_t hi2
) {
    __m256i lo1_v = _mm256_set1_epi8((char)lo1);
    __m256i hi1_v = _mm256_set1_epi8((char)hi1);
    __m256i lo2_v = _mm256_set1_epi8((char)lo2);
    __m256i hi2_v = _mm256_set1_epi8((char)hi2);
    size_t total = 0;
    while (len - total >= 32) {
        __m256i data = _mm256_loadu_si256((const __m256i *)(ptr + total));
        __m256i c1 = _mm256_cmpeq_epi8(_mm256_min_epu8(_mm256_max_epu8(data, lo1_v), hi1_v), data);
        __m256i c2 = _mm256_cmpeq_epi8(_mm256_min_epu8(_mm256_max_epu8(data, lo2_v), hi2_v), data);
        __m256i eq = _mm256_or_si256(c1, c2);
        unsigned mask = (unsigned)_mm256_movemask_epi8(eq);
        if (mask != 0xFFFFFFFFu) {
            break;
        }
        total += 32;
    }
    return total;
}
