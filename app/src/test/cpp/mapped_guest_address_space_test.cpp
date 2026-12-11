    testCompareWriteAtomicityForAllSupportedWidths();

    // Atmosphere's ARM64 TLR is 0x200 bytes; the host mapping packs eight
    // regions per 4 KiB page and frees the backing page when the last slot exits.
    {
        MappedGuestAddressSpace tlsMemory(2 * MappedGuestAddressSpace::kThreadLocalPageSize);
        std::array<uint64_t, 9> tlsAddresses{};
        for (auto& address : tlsAddresses)
            assert(tlsMemory.allocateThreadLocalRegion(address));
        assert(tlsMemory.mappedBytes() == 2 * MappedGuestAddressSpace::kThreadLocalPageSize);
        assert(tlsMemory.mappingCount() == 2);
        for (size_t i = 0; i < 8; ++i) {
            assert(tlsAddresses[i] % GuestThreadLocalRegionLayout::Size == 0);
            assert((tlsAddresses[i] & ~(uint64_t{0xFFF})) ==
                   (tlsAddresses[0] & ~(uint64_t{0xFFF})));
        }
        assert((tlsAddresses[8] & ~(uint64_t{0xFFF})) !=
               (tlsAddresses[0] & ~(uint64_t{0xFFF})));

        const uint8_t secret[4] = {0xDE, 0xAD, 0xBE, 0xEF};
        assert(tlsMemory.write(tlsAddresses[3] +
            GuestThreadLocalRegionLayout::ThreadHandleOffset,
            secret, sizeof(secret)));
        assert(tlsMemory.releaseThreadLocalRegion(tlsAddresses[3]));
        assert(!tlsMemory.releaseThreadLocalRegion(tlsAddresses[3]));
        uint64_t reusedAddress = 0;
        assert(tlsMemory.allocateThreadLocalRegion(reusedAddress));
        assert(reusedAddress == tlsAddresses[3]);
        uint8_t cleared[GuestThreadLocalRegionLayout::Size]{};
        std::array<uint8_t, GuestThreadLocalRegionLayout::Size> observed{};
        assert(tlsMemory.read(reusedAddress, observed.data(), observed.size()));
        assert(observed == cleared);

        assert(!tlsMemory.releaseThreadLocalRegion(reusedAddress + 1));
        assert(!tlsMemory.unmap(tlsAddresses[0] & ~uint64_t{0xFFF}));
        assert(!tlsMemory.protect(tlsAddresses[0] & ~uint64_t{0xFFF}, rw));
        assert(tlsMemory.releaseThreadLocalRegion(reusedAddress));
        for (size_t i = 0; i < tlsAddresses.size(); ++i) {
            if (i == 3) continue; // slot was released and allocated again above
            assert(tlsMemory.releaseThreadLocalRegion(tlsAddresses[i]));
        }
        assert(tlsMemory.mappedBytes() == 0 && tlsMemory.mappingCount() == 0);
    }

    // A TLS VA collision is skipped, and budget exhaustion leaves the output
    // zero without inserting partial page or slot metadata.
    {
        MappedGuestAddressSpace collisionMemory(2 * MappedGuestAddressSpace::kThreadLocalPageSize);
        assert(collisionMemory.map(MappedGuestAddressSpace::kThreadLocalArenaTop,
            MappedGuestAddressSpace::kThreadLocalPageSize, rw));
        uint64_t address = UINT64_MAX;
        assert(collisionMemory.allocateThreadLocalRegion(address));
        assert(address != MappedGuestAddressSpace::kThreadLocalArenaTop);
        assert(collisionMemory.releaseThreadLocalRegion(address));
        assert(collisionMemory.unmap(MappedGuestAddressSpace::kThreadLocalArenaTop));
        assert(collisionMemory.mappedBytes() == 0);

        MappedGuestAddressSpace constrained(MappedGuestAddressSpace::kThreadLocalPageSize);
        std::array<uint64_t, MappedGuestAddressSpace::kThreadLocalRegionsPerPage> slots{};
        for (auto& slot : slots) assert(constrained.allocateThreadLocalRegion(slot));
        uint64_t exhaustedAddress = UINT64_MAX;
        assert(!constrained.allocateThreadLocalRegion(exhaustedAddress));
        assert(exhaustedAddress == 0);
        for (auto slot : slots) assert(constrained.releaseThreadLocalRegion(slot));
        assert(constrained.mappedBytes() == 0 && constrained.mappingCount() == 0);
    }