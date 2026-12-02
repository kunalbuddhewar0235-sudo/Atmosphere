#pragma once
#include "maxwell_register_state.h"
#include <cstddef>
#include <cstdint>
#include <string>
#include <unordered_map>
#include <vector>
namespace peanuts::maxwell {
struct DispatchReport { bool ok=false; std::string error; size_t writes=0; size_t matched=0; size_t unhandled=0; std::vector<std::string> matchedLabels; };
class MethodDispatcher {
public:
 bool bind(uint8_t subchannel,uint16_t method,const std::string& handlerLabel);
 DispatchReport dispatch(const DecodeResult& decoded,RegisterState& state,size_t maxEvents=65536) const;
 size_t bindingCount() const{return bindings_.size();}
 const std::string& error() const{return error_;}
private:
 static uint32_t key(uint8_t subchannel,uint16_t method);
 std::unordered_map<uint32_t,std::string> bindings_;
 std::string error_;
};
}
