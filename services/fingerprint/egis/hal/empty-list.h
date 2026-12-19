// SPDX-License-Identifier: Apache-2.0
#pragma once
#include <cstdint>
#include <cstring>
#include <span>
namespace pdx {
// ET617 registrations are variable-length. 312 is the buffer capacity.
// Validate the complete fixed header and the length of the optional name
// before ParseRegistrations. Never pad a missing slot with an implicit zero.
inline bool registrationShape(std::span<const uint8_t> d) {
    constexpr size_t header = 10 * 4 + 10 + 4;
    if (d.size() < header || d.size() > 312)
        return false;
    uint32_t length;
    std::memcpy(&length, d.data() + header - 4, 4);
    return length <= 256 && length <= d.size() - header;
}
} // namespace pdx
