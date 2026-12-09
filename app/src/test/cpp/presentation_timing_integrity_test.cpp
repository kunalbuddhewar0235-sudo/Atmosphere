#include "presentation_timing_integrity.h"
#include <cassert>
#include <cmath>
#include <iostream>
#include <string>
using peanuts::presentation::PresentTimingMode;
using peanuts::presentation::PresentationTimingAuditInput;
using peanuts::presentation::evaluatePresentationTimingAudit;
int main(){
 PresentationTimingAuditInput fifo{};fifo.successfulPresentRequests=1000;fifo.uniqueTimingRecords=1000;fifo.nonzeroActualTimestampRecords=1000;fifo.finalDrainStable=true;
 auto a=evaluatePresentationTimingAudit(PresentTimingMode::Fifo,fifo);assert(a.integrityStatus==std::string("COMPLETE_RECORD_COVERAGE"));assert(a.collectionPassed&&a.recordCoverageComplete&&a.validationPassed);assert(a.unreturnedRequests==0&&std::fabs(a.timestampCoveragePercent-100.0)<0.0001);
 auto fMissing=fifo;fMissing.uniqueTimingRecords=999;fMissing.nonzeroActualTimestampRecords=999;auto b=evaluatePresentationTimingAudit(PresentTimingMode::Fifo,fMissing);assert(b.integrityStatus==std::string("PARTIAL_RECORD_COVERAGE")&&b.collectionPassed&&!b.validationPassed&&b.unreturnedRequests==1);
 auto fZero=fifo;fZero.zeroActualTimestampRecords=1;fZero.nonzeroActualTimestampRecords=999;auto c=evaluatePresentationTimingAudit(PresentTimingMode::Fifo,fZero);assert(c.integrityStatus==std::string("PARTIAL_RECORD_COVERAGE")&&!c.validationPassed);
 PresentationTimingAuditInput mb{};mb.successfulPresentRequests=1000;mb.uniqueTimingRecords=996;mb.nonzeroActualTimestampRecords=995;mb.zeroActualTimestampRecords=1;mb.mailboxNotDisplayedRecords=1;mb.finalDrainStable=true;
 auto d=evaluatePresentationTimingAudit(PresentTimingMode::Mailbox,mb);assert(d.integrityStatus==std::string("MAILBOX_SPARSE_RECORDS_ALLOWED"));assert(d.collectionPassed&&d.validationPassed&&!d.recordCoverageComplete);assert(d.unreturnedRequests==4&&std::fabs(d.recordCoveragePercent-99.6)<0.0001);
 auto unknownZero=mb;unknownZero.mailboxNotDisplayedRecords=0;
 auto unknownZeroAudit=evaluatePresentationTimingAudit(PresentTimingMode::Mailbox,unknownZero);
 assert(unknownZeroAudit.integrityStatus==std::string("MAILBOX_UNCLASSIFIED_ZERO_TIMESTAMPS"));
 assert(!unknownZeroAudit.collectionPassed&&!unknownZeroAudit.validationPassed);
 auto timestampMismatch=mb;timestampMismatch.nonzeroActualTimestampRecords=994;
 auto timestampMismatchAudit=evaluatePresentationTimingAudit(PresentTimingMode::Mailbox,timestampMismatch);
 assert(timestampMismatchAudit.integrityStatus==std::string("MAILBOX_DISPLAYED_TIMESTAMP_COUNT_MISMATCH"));
 assert(!timestampMismatchAudit.collectionPassed&&!timestampMismatchAudit.validationPassed);assert(std::fabs(d.returnedRecordTimestampCoveragePercent-(100.0*995.0/996.0))<0.0001);assert(std::string(d.coveragePolicy).find("MAILBOX")==0);
 auto mbZero=mb;mbZero.uniqueTimingRecords=1000;mbZero.nonzeroActualTimestampRecords=990;mbZero.zeroActualTimestampRecords=10;mbZero.mailboxNotDisplayedRecords=10;auto e=evaluatePresentationTimingAudit(PresentTimingMode::Mailbox,mbZero);assert(e.integrityStatus==std::string("MAILBOX_SPARSE_RECORDS_ALLOWED")&&e.validationPassed);
 auto mbNoTime=mb;mbNoTime.nonzeroActualTimestampRecords=0;mbNoTime.zeroActualTimestampRecords=996;mbNoTime.mailboxNotDisplayedRecords=996;auto f=evaluatePresentationTimingAudit(PresentTimingMode::Mailbox,mbNoTime);assert(f.integrityStatus==std::string("MAILBOX_NO_DISPLAYED_TIMESTAMPS")&&f.collectionPassed&&!f.validationPassed);
 auto q=mb;q.queryFailures=1;assert(std::string(evaluatePresentationTimingAudit(PresentTimingMode::Mailbox,q).integrityStatus)=="QUERY_ERROR");
 auto r=mb;r.readFailures=1;assert(std::string(evaluatePresentationTimingAudit(PresentTimingMode::Mailbox,r).integrityStatus)=="READ_ERROR");
 auto timeout=mb;timeout.finalDrainTimedOut=true;timeout.finalDrainStable=false;auto t=evaluatePresentationTimingAudit(PresentTimingMode::Mailbox,timeout);assert(t.integrityStatus==std::string("INCOMPLETE_DRAIN")&&!t.validationPassed);
 auto retry=mb;retry.incompleteReadRetryExhaustions=1;assert(std::string(evaluatePresentationTimingAudit(PresentTimingMode::Mailbox,retry).integrityStatus)=="INCOMPLETE_DRAIN");
 auto retired=mb;retired.retirementDrainTimedOut=true;assert(std::string(evaluatePresentationTimingAudit(PresentTimingMode::Mailbox,retired).integrityStatus)=="INCOMPLETE_DRAIN");
 auto dup=mb;dup.duplicateRecords=1;assert(std::string(evaluatePresentationTimingAudit(PresentTimingMode::Mailbox,dup).integrityStatus)=="DUPLICATE_RECORDS");
 auto invalid=mb;invalid.uniqueTimingRecords=1001;invalid.nonzeroActualTimestampRecords=1001;assert(std::string(evaluatePresentationTimingAudit(PresentTimingMode::Mailbox,invalid).integrityStatus)=="INVALID_RECORD_COUNTS");
 auto missing=mb;missing.functionsAvailable=false;assert(std::string(evaluatePresentationTimingAudit(PresentTimingMode::Mailbox,missing).integrityStatus)=="UNAVAILABLE_FUNCTIONS");
 std::cout<<"Presentation timing integrity tests: PASS\n";return 0;
}
