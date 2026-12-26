#include <assert.h>
#include "owner-result.h"

int main(void)
{
	assert(sony_nfc_available(0,0,1,0));
	assert(sony_nfc_available(0,10,1,0xff));
	assert(!sony_nfc_available(0,0,0,0));
	assert(!sony_nfc_available(0,0,1,0xff));
	for (int x=-110; x<=256; x++) {
		assert(!sony_nfc_available(-1,x,1,0));
		assert(!sony_nfc_available(0,x,1,1));
		assert(!sony_nfc_available(0,x,2,0));
		assert(!sony_nfc_available(0,x,1,42));
		if (x && x!=10)
			assert(!sony_nfc_available(0,x,1,0));
	}
}
