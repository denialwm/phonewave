// Only factory unit selectors requested by this device's MPSS during boot.
static int allowed(unsigned int id)
{
    switch (id) {
    case 4901: case 4902: case 2011: case 2010: case 2503:
    case 2129: case 2130:
    case 2209: case 2003: case 2015:
        return 1;
    default:
        return 0;
    }
}
