// Copyright OpenFX and contributors to the OpenFX project.
// SPDX-License-Identifier: BSD-3-Clause

// ofx host

// ofx
#include "ofxCore.h"
#include "ofxImageEffect.h"

// ofx host
#include "ofxhMemory.h"
#include <cstddef>
#include <cstdint>
#include <limits>
#include <new>
#include <stdexcept>
#include <utility>

namespace OFX {

  namespace Host {

    namespace Memory {

      SuiteBudget::Reservation::Reservation(Reservation&& other) noexcept
          : _owner(std::exchange(other._owner, nullptr)), _bytes(other._bytes) {}

      SuiteBudget::Reservation::~Reservation() {
        if (_owner) { _owner->release(_bytes); }
      }

      SuiteBudget::GrantScope::GrantScope(SuiteBudget& owner, const void* context, Acquire acquire) {
        if (!acquire) { return; }
        std::lock_guard<std::mutex> growth(owner._growth);
        std::lock_guard<std::mutex> meter(owner._gate);
        if (owner._acquire) {
          throw std::logic_error("invalid OFX memory grant binding");
        }
        owner._limit = owner._used;
        owner._grantContext = context;
        owner._acquire = acquire;
        _owner = &owner;
      }

      SuiteBudget::GrantScope::~GrantScope() { close(); }

      size_t SuiteBudget::GrantScope::close() noexcept {
        auto* owner = std::exchange(_owner, nullptr);
        if (!owner) { return 0; }
        std::lock_guard<std::mutex> growth(owner->_growth);
        std::lock_guard<std::mutex> meter(owner->_gate);
        owner->_acquire = nullptr;
        owner->_grantContext = nullptr;
        // No unused credit survives beyond the borrowed action.
        owner->_limit = owner->_used;
        return owner->_limit;
      }

      SuiteBudget::Reservation SuiteBudget::reserve(size_t bytes) {
        {
          std::lock_guard<std::mutex> meter(_gate);
          if (bytes <= _limit - _used) {
            _used += bytes;
            return Reservation(*this, bytes);
          }
        }

        std::lock_guard<std::mutex> growth(_growth);
        std::unique_lock<std::mutex> meter(_gate);
        while (bytes > _limit - _used) {
          if (!_acquire || bytes > std::numeric_limits<size_t>::max() - _used) {
            throw std::bad_alloc();
          }
          const auto required = _used + bytes;
          meter.unlock();
          const bool granted = _acquire(_grantContext, required);
          meter.lock();
          if (!granted) { throw std::bad_alloc(); }
          // Another allocation may have used previously funded capacity while
          // the meter was unlocked. Recheck before spending the new grant.
          _limit = required;
        }
        _used += bytes;
        return Reservation(*this, bytes);
      }

      size_t SuiteBudget::used() const {
        std::lock_guard<std::mutex> lock(_gate);
        return _used;
      }

      bool SuiteBudget::setLimit(size_t bytes) {
        std::lock_guard<std::mutex> growth(_growth);
        std::lock_guard<std::mutex> meter(_gate);
        if (_acquire || bytes < _used) {
          return false;
        }
        _limit = bytes;
        return true;
      }

      bool SuiteBudget::settleLimit(size_t& retained) {
        std::lock_guard<std::mutex> growth(_growth);
        std::lock_guard<std::mutex> meter(_gate);
        if (_acquire) { return false; }
        _limit = _used;
        retained = _limit;
        return true;
      }

      void SuiteBudget::release(size_t bytes) noexcept {
        std::lock_guard<std::mutex> lock(_gate);
        _used -= bytes;
      }

      void* SuiteBudget::do_allocate(size_t bytes, size_t alignment) {
        auto charge = reserve(bytes);
        auto* storage = alignment > alignof(std::max_align_t)
            ? ::operator new(bytes, std::align_val_t(alignment))
            : ::operator new(bytes);
        // The allocator transfers the charge to do_deallocate with the storage.
        charge._owner = nullptr;
        return storage;
      }

      void SuiteBudget::do_deallocate(void* storage, size_t bytes, size_t alignment) {
        if (alignment > alignof(std::max_align_t)) {
          ::operator delete(storage, std::align_val_t(alignment));
        } else {
          ::operator delete(storage);
        }
        release(bytes);
      }

      bool SuiteBudget::do_is_equal(const std::pmr::memory_resource& other) const noexcept {
        return &other == this;
      }

      Instance::Instance() : _ptr(0), _locked(0) {}

      Instance::~Instance() {
        delete [] _ptr;
      }

      bool Instance::alloc(size_t nBytes) {
        if (_locked.load(std::memory_order_relaxed) == 0) {
          if(_ptr)
            freeMem();
          _ptr = new char[nBytes];
          return true;
        }
        else
          return false;
      }

      OfxImageMemoryHandle Instance::getHandle(){
        return (OfxImageMemoryHandle)this;
      }

      void Instance::freeMem(){
        delete [] _ptr;
        _ptr = 0;
        _locked.store(0, std::memory_order_relaxed);
      }

      void* Instance::getPtr() {
        return _ptr;
      }

      bool Instance::lock() {
        if (!_ptr) { return false; }
        auto count = _locked.load(std::memory_order_relaxed);
        while (count != std::numeric_limits<unsigned>::max()) {
          if (_locked.compare_exchange_weak(count, count + 1, std::memory_order_relaxed)) {
            return true;
          }
        }
        return false;
      }

      void Instance::unlock() {
        auto count = _locked.load(std::memory_order_relaxed);
        while (count != 0 &&
               !_locked.compare_exchange_weak(count, count - 1, std::memory_order_relaxed)) {}
      }

      SuiteBudget::Reservation Pool::reserve(size_t payload) {
        if (payload > std::numeric_limits<size_t>::max() - sizeof(Instance)) {
          throw std::bad_alloc();
        }
        return _budget.reserve(sizeof(Instance) + (payload ? payload : 1));
      }

      OfxImageMemoryHandle Pool::allocate(size_t payload) {
        auto charge = reserve(payload);
        auto memory = std::make_unique<Instance>();
        if (!memory->alloc(payload)) {
          return nullptr;
        }
        return adopt(std::move(charge), std::move(memory));
      }

      OfxImageMemoryHandle Pool::adopt(SuiteBudget::Reservation&& charge, std::unique_ptr<Instance>&& memory) {
        // Ticket values are opaque and never reused, including across host
        // generations. They do not carry an address owned by the allocator.
        static std::atomic<std::uintptr_t> lastTicket{0};
        auto previous = lastTicket.load(std::memory_order_relaxed);
        do {
          if (previous == std::numeric_limits<std::uintptr_t>::max()) {
            return nullptr;
          }
        } while (!lastTicket.compare_exchange_weak(previous, previous + 1,
                                                    std::memory_order_relaxed));
        const auto handle = reinterpret_cast<OfxImageMemoryHandle>(previous + 1);
        std::lock_guard<std::mutex> lock(_gate);
        _live.try_emplace(handle, std::move(charge), std::move(memory));
        return handle;
      }

      OfxStatus Pool::free(OfxImageMemoryHandle handle) {
        // Remove the handle before destroying its backing, outside the gate.
        const auto entry = [this, handle] {
          std::lock_guard<std::mutex> lock(_gate);
          return _live.extract(handle);
        }();
        return entry.empty() ? kOfxStatErrBadHandle : kOfxStatOK;
      }

      OfxStatus Pool::lock(OfxImageMemoryHandle handle, void** output) {
        std::lock_guard<std::mutex> lock(_gate);
        const auto entry = _live.find(handle);
        if (entry == _live.end()) {
          return kOfxStatErrBadHandle;
        }
        if (!entry->second.memory->lock()) {
          return kOfxStatErrMemory;
        }
        *output = entry->second.memory->getPtr();
        return *output ? kOfxStatOK : kOfxStatErrMemory;
      }

      OfxStatus Pool::unlock(OfxImageMemoryHandle handle) {
        std::lock_guard<std::mutex> lock(_gate);
        const auto entry = _live.find(handle);
        if (entry == _live.end()) {
          return kOfxStatErrBadHandle;
        }
        entry->second.memory->unlock();
        return kOfxStatOK;
      }

    } // Memory

  } // Host

} // OFX
