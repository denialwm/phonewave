// SPDX-License-Identifier: Apache-2.0
#include "empty-list.h"
#include <array>
#include <cassert>
int main() {
    std::array<uint8_t,313> data{};
    auto check=[&](size_t n,uint32_t size) {
        std::memcpy(data.data()+50,&size,4);
        return pdx::registrationShape(std::span(data).first(n));
    };
    for(unsigned n=0;n<54;n++)assert(!check(n,0));
    assert(check(56,0) && check(56,2) && check(105,51) && check(312,256));
    assert(!check(56,3) && !check(105,52) && !check(312,257));
    assert(!check(313,0) && !check(312,UINT32_MAX));
}
