/* Device memory must be read one aligned word at a time. */
unsigned int rp1_read32(const volatile unsigned int *address)
{
    return *address;
}
