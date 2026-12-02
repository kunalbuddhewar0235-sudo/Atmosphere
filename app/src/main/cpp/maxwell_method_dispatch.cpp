#include "maxwell_method_dispatch.h"
namespace peanuts::maxwell {
uint32_t MethodDispatcher::key(uint8_t subchannel,uint16_t method){return (static_cast<uint32_t>(subchannel)<<13u)|(method>>2u);}
bool MethodDispatcher::bind(uint8_t subchannel,uint16_t method,const std::string& label){
 error_.clear();
 if(subchannel>7||method>0x7ffcu||(method&3u)||label.empty()){error_="invalidDispatchBinding";return false;}
 const auto k=key(subchannel,method);
 if(bindings_.find(k)!=bindings_.end()){error_="duplicateDispatchBinding";return false;}
 bindings_.emplace(k,label);return true;
}
DispatchReport MethodDispatcher::dispatch(const DecodeResult& decoded,RegisterState& state,size_t maxEvents) const{
 DispatchReport r;
 if(!decoded.ok){r.error="decodeResultNotSuccessful";return r;}
 if(decoded.writes.size()>maxEvents){r.error="dispatchEventLimitExceeded";return r;}
 if(!state.apply(decoded)){r.error=state.error();return r;}
 r.writes=decoded.writes.size();
 for(const auto&w:decoded.writes){const auto it=bindings_.find(key(w.subchannel,w.method));if(it==bindings_.end())++r.unhandled;else{++r.matched;r.matchedLabels.push_back(it->second);}}
 r.ok=true;return r;
}
}
