
// Copyright OpenFX and contributors to the OpenFX project.
// SPDX-License-Identifier: BSD-3-Clause

#ifndef OFX_MEMORY_H
#define OFX_MEMORY_H

#include "ofxImageEffect.h"

#include <atomic>
#include <limits>
#include <map>
#include <memory>
#include <memory_resource>
#include <mutex>
#include <utility>

namespace OFX {

  namespace Host {

    namespace Memory {

      // Charge the sizes requested by the two OFX memory suites, including
      // their registry nodes. The upstream allocator's bookkeeping is private.
      class SuiteBudget final : public std::pmr::memory_resource {
      public:
        class Reservation {
        public:
          Reservation() noexcept = default;
          Reservation(Reservation&& other) noexcept;
          ~Reservation();

        private:
          friend class SuiteBudget;
          Reservation(SuiteBudget& owner, size_t bytes) noexcept : _owner(&owner), _bytes(bytes) {}
          SuiteBudget* _owner = nullptr;
          size_t _bytes = 0;
        };

        // The caller already owns the live backing on entry. Further growth
        // requires a grant for the exact total. The grant must not call back
        // into this host or wait for code running within the native action.
        class GrantScope final {
        public:
          using Acquire = bool (*)(const void*, size_t) noexcept;
          GrantScope(SuiteBudget& owner, const void* context, Acquire acquire);
          ~GrantScope();
          // Return the exact capacity still usable outside this action.
          size_t close() noexcept;
          GrantScope(const GrantScope&) = delete;
          GrantScope& operator=(const GrantScope&) = delete;

        private:
          SuiteBudget* _owner = nullptr;
        };

        Reservation reserve(size_t bytes);
        size_t used() const;
        // The owner may tighten the budget without invalidating live allocations.
        bool setLimit(size_t bytes);
        bool settleLimit(size_t& retained);

      private:
        void release(size_t bytes) noexcept;
        void* do_allocate(size_t bytes, size_t alignment) override;
        void do_deallocate(void* address, size_t bytes, size_t alignment) override;
        bool do_is_equal(const std::pmr::memory_resource& other) const noexcept override;

        // Growth and binding changes serialize independently of the meter so
        // returning a charge never waits on the external grant itself.
        std::mutex _growth;
        mutable std::mutex _gate;
        size_t _used = 0;
        size_t _limit = std::numeric_limits<size_t>::max();
        const void* _grantContext = nullptr;
        GrantScope::Acquire _acquire = nullptr;
      };

      class Instance {
      public:
        Instance();

        virtual ~Instance();
        virtual bool alloc(size_t nBytes);
        virtual OfxImageMemoryHandle getHandle();
        virtual void freeMem();
        virtual void* getPtr();
        virtual bool lock();
        virtual void unlock();

        virtual bool verifyMagic() { return true; }

      protected:
        // Allocation and destruction are exclusive lifetime operations.
        // Concurrent Suite callbacks may pin the same published allocation.
        char* _ptr;
        std::atomic<unsigned> _locked;
      };

      // Owns allocations published by the Image Effect Suite. A Host outlives
      // its plugin instances and module unload, including cleanup callbacks.
      class Pool {
      public:
        explicit Pool(SuiteBudget& budget) : _budget(budget), _live(&budget) {}
        SuiteBudget::Reservation reserve(size_t payload);
        OfxImageMemoryHandle allocate(size_t payload);
        OfxImageMemoryHandle adopt(SuiteBudget::Reservation&&, std::unique_ptr<Instance>&&);
        OfxStatus free(OfxImageMemoryHandle);
        OfxStatus lock(OfxImageMemoryHandle, void**);
        OfxStatus unlock(OfxImageMemoryHandle);

      private:
        struct Entry {
          SuiteBudget::Reservation charge;
          std::unique_ptr<Instance> memory;

          Entry(SuiteBudget::Reservation&& reservation, std::unique_ptr<Instance>&& allocation)
              : charge(std::move(reservation)), memory(std::move(allocation)) {}
        };

        SuiteBudget& _budget;
        std::mutex _gate;
        std::pmr::map<OfxImageMemoryHandle, Entry> _live;
      };

    } // Memory

  } // Host

} // OFX

#endif // OFX_MEMORY_H
