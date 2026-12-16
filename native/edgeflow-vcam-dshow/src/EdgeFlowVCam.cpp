#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <dshow.h>
#include <initguid.h>
#include <atomic>
#include <cstdint>
#include <cstring>

// {E7F20A10-4D3C-4B88-9F11-223344556677}
DEFINE_GUID(CLSID_EdgeFlowVCam,
    0xe7f20a10, 0x4d3c, 0x4b88, 0x9f, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77);

static const wchar_t* kFilterName = L"EdgeFlow Wireless Camera";
static const wchar_t* kShmName    = L"Local\\EdgeFlowVCamFrame";
static const wchar_t* kEventName  = L"Local\\EdgeFlowVCamEvent";
static const uint32_t kVcamMagic  = 0xEF20CA31u;
static const size_t   kMaxFrameBytes = 1920 * 1080 * 2;
static const size_t   kShmHeaderSize = 64;
static const size_t   kShmTotalSize  = kShmHeaderSize + kMaxFrameBytes * 2;

#pragma pack(push, 1)
struct VCamSharedHeader {
    uint32_t magic;
    uint32_t width;
    uint32_t height;
    uint32_t stride;
    std::atomic<uint32_t> active_slot;
    std::atomic<uint64_t> frame_seq;
    std::atomic<uint64_t> pts_us;
    uint8_t  pad[24];
};
#pragma pack(pop)

static std::atomic<long> g_dllRefCount{0};
static HMODULE g_hModule = nullptr;

class EdgeFlowPin;

class EdgeFlowFilter final : public IBaseFilter {
public:
    EdgeFlowFilter();
    ~EdgeFlowFilter();

    STDMETHODIMP QueryInterface(REFIID riid, void** ppv) override;
    STDMETHODIMP_(ULONG) AddRef() override;
    STDMETHODIMP_(ULONG) Release() override;

    STDMETHODIMP GetClassID(CLSID* pClsID) override;
    STDMETHODIMP Stop() override;
    STDMETHODIMP Pause() override;
    STDMETHODIMP Run(REFERENCE_TIME tStart) override;
    STDMETHODIMP GetState(DWORD dwMilliSecsTimeout, FILTER_STATE* State) override;
    STDMETHODIMP SetSyncSource(IReferenceClock* pClock) override;
    STDMETHODIMP GetSyncSource(IReferenceClock** pClock) override;
    STDMETHODIMP EnumPins(IEnumPins** ppEnum) override;
    STDMETHODIMP FindPin(LPCWSTR Id, IPin** ppPin) override;
    STDMETHODIMP QueryFilterInfo(FILTER_INFO* pInfo) override;
    STDMETHODIMP JoinFilterGraph(IFilterGraph* pGraph, LPCWSTR pName) override;
    STDMETHODIMP QueryVendorInfo(LPWSTR* pVendorInfo) override;

    FILTER_STATE state() const { return m_state; }

private:
    std::atomic<ULONG> m_ref{1};
    FILTER_STATE m_state = State_Stopped;
    IFilterGraph* m_graph = nullptr;
    IReferenceClock* m_clock = nullptr;
    EdgeFlowPin* m_pin = nullptr;
    CRITICAL_SECTION m_cs{};
};

class EdgeFlowPin final : public IPin, public IAMStreamConfig, public IKsPropertySet {
public:
    explicit EdgeFlowPin(EdgeFlowFilter* parent);
    ~EdgeFlowPin();

    // IUnknown
    STDMETHODIMP QueryInterface(REFIID riid, void** ppv) override;
    STDMETHODIMP_(ULONG) AddRef() override;
    STDMETHODIMP_(ULONG) Release() override;

    // IPin
    STDMETHODIMP Connect(IPin* pReceivePin, const AM_MEDIA_TYPE* pmt) override;
    STDMETHODIMP ReceiveConnection(IPin* pConnector, const AM_MEDIA_TYPE* pmt) override;
    STDMETHODIMP Disconnect() override;
    STDMETHODIMP ConnectedTo(IPin** pPin) override;
    STDMETHODIMP ConnectionMediaType(AM_MEDIA_TYPE* pmt) override;
    STDMETHODIMP QueryPinInfo(PIN_INFO* pInfo) override;
    STDMETHODIMP QueryDirection(PIN_DIRECTION* pPinDir) override;
    STDMETHODIMP QueryId(LPWSTR* Id) override;
    STDMETHODIMP QueryAccept(const AM_MEDIA_TYPE* pmt) override;
    STDMETHODIMP EnumMediaTypes(IEnumMediaTypes** ppEnum) override;
    STDMETHODIMP QueryInternalConnections(IPin** apPin, ULONG* nPin) override;
    STDMETHODIMP EndOfStream() override { return S_OK; }
    STDMETHODIMP BeginFlush() override { return S_OK; }
    STDMETHODIMP EndFlush() override { return S_OK; }
    STDMETHODIMP NewSegment(REFERENCE_TIME, REFERENCE_TIME, double) override { return S_OK; }

    // IAMStreamConfig
    STDMETHODIMP SetFormat(AM_MEDIA_TYPE* pmt) override;
    STDMETHODIMP GetFormat(AM_MEDIA_TYPE** ppmt) override;
    STDMETHODIMP GetNumberOfCapabilities(int* piCount, int* piSize) override;
    STDMETHODIMP GetStreamCaps(int iIndex, AM_MEDIA_TYPE** ppmt, BYTE* pSCC) override;

    // IKsPropertySet
    STDMETHODIMP Set(REFGUID, DWORD, LPVOID, DWORD, LPVOID, DWORD) override { return E_NOTIMPL; }
    STDMETHODIMP Get(REFGUID guidPropSet, DWORD dwPropID, LPVOID, DWORD, LPVOID pPropData, DWORD cbPropData, DWORD* pcbReturned) override;
    STDMETHODIMP QuerySupported(REFGUID guidPropSet, DWORD dwPropID, DWORD* pTypeSupport) override;

    void StartStreaming();
    void StopStreaming();
    HRESULT BuildYuy2MediaType(AM_MEDIA_TYPE* pmt, int w, int h, int fps);

private:
    static DWORD WINAPI StreamThreadProc(LPVOID param);
    void StreamLoop();

    EdgeFlowFilter* m_parent;
    IPin* m_connected = nullptr;
    IMemInputPin* m_memInput = nullptr;
    AM_MEDIA_TYPE m_mt{};
    int m_width = 1280;
    int m_height = 720;
    int m_fps = 60;
    std::atomic<bool> m_running{false};
    HANDLE m_thread = nullptr;
};

class EdgeFlowEnumPins final : public IEnumPins {
public:
    explicit EdgeFlowEnumPins(IPin* pin, ULONG pos = 0) : m_pin(pin), m_pos(pos) {
        if (m_pin) m_pin->AddRef();
    }
    ~EdgeFlowEnumPins() { if (m_pin) m_pin->Release(); }

    STDMETHODIMP QueryInterface(REFIID riid, void** ppv) override {
        if (riid == IID_IUnknown || riid == IID_IEnumPins) { *ppv = this; AddRef(); return S_OK; }
        *ppv = nullptr; return E_NOINTERFACE;
    }
    STDMETHODIMP_(ULONG) AddRef() override { return ++m_ref; }
    STDMETHODIMP_(ULONG) Release() override {
        ULONG r = --m_ref;
        if (r == 0) delete this;
        return r;
    }
    STDMETHODIMP Next(ULONG cPins, IPin** ppPins, ULONG* pcFetched) override {
        ULONG fetched = 0;
        if (cPins > 0 && m_pos == 0 && m_pin) {
            ppPins[0] = m_pin;
            m_pin->AddRef();
            m_pos = 1;
            fetched = 1;
        }
        if (pcFetched) *pcFetched = fetched;
        return (fetched == cPins) ? S_OK : S_FALSE;
    }
    STDMETHODIMP Skip(ULONG cPins) override { m_pos += cPins; return (m_pos <= 1) ? S_OK : S_FALSE; }
    STDMETHODIMP Reset() override { m_pos = 0; return S_OK; }
    STDMETHODIMP Clone(IEnumPins** ppEnum) override {
        *ppEnum = new EdgeFlowEnumPins(m_pin, m_pos);
        return S_OK;
    }
private:
    std::atomic<ULONG> m_ref{1};
    IPin* m_pin;
    ULONG m_pos;
};

class EdgeFlowEnumMT final : public IEnumMediaTypes {
public:
    explicit EdgeFlowEnumMT(EdgeFlowPin* pin, ULONG pos = 0) : m_pin(pin), m_pos(pos) {
        m_pin->AddRef();
    }
    ~EdgeFlowEnumMT() { m_pin->Release(); }
    STDMETHODIMP QueryInterface(REFIID riid, void** ppv) override {
        if (riid == IID_IUnknown || riid == IID_IEnumMediaTypes) { *ppv = this; AddRef(); return S_OK; }
        *ppv = nullptr; return E_NOINTERFACE;
    }
    STDMETHODIMP_(ULONG) AddRef() override { return ++m_ref; }
    STDMETHODIMP_(ULONG) Release() override { ULONG r = --m_ref; if (r == 0) delete this; return r; }
    STDMETHODIMP Next(ULONG cMediaTypes, AM_MEDIA_TYPE** ppMediaTypes, ULONG* pcFetched) override {
        ULONG fetched = 0;
        if (cMediaTypes > 0 && m_pos == 0) {
            auto* pmt = (AM_MEDIA_TYPE*)CoTaskMemAlloc(sizeof(AM_MEDIA_TYPE));
            ZeroMemory(pmt, sizeof(AM_MEDIA_TYPE));
            m_pin->BuildYuy2MediaType(pmt, 1280, 720, 60);
            ppMediaTypes[0] = pmt;
            m_pos = 1;
            fetched = 1;
        }
        if (pcFetched) *pcFetched = fetched;
        return (fetched == cMediaTypes) ? S_OK : S_FALSE;
    }
    STDMETHODIMP Skip(ULONG c) override { m_pos += c; return (m_pos <= 1) ? S_OK : S_FALSE; }
    STDMETHODIMP Reset() override { m_pos = 0; return S_OK; }
    STDMETHODIMP Clone(IEnumMediaTypes** ppEnum) override { *ppEnum = new EdgeFlowEnumMT(m_pin, m_pos); return S_OK; }
private:
    std::atomic<ULONG> m_ref{1};
    EdgeFlowPin* m_pin;
    ULONG m_pos;
};

// EdgeFlowFilter implementation
EdgeFlowFilter::EdgeFlowFilter() {
    ++g_dllRefCount;
    InitializeCriticalSection(&m_cs);
    m_pin = new EdgeFlowPin(this);
}

EdgeFlowFilter::~EdgeFlowFilter() {
    delete m_pin;
    if (m_clock) m_clock->Release();
    DeleteCriticalSection(&m_cs);
    --g_dllRefCount;
}

STDMETHODIMP EdgeFlowFilter::QueryInterface(REFIID riid, void** ppv) {
    if (riid == IID_IUnknown || riid == IID_IBaseFilter || riid == IID_IMediaFilter || riid == IID_IPersist) {
        *ppv = static_cast<IBaseFilter*>(this);
        AddRef();
        return S_OK;
    }
    *ppv = nullptr;
    return E_NOINTERFACE;
}
STDMETHODIMP_(ULONG) EdgeFlowFilter::AddRef() { return ++m_ref; }
STDMETHODIMP_(ULONG) EdgeFlowFilter::Release() {
    ULONG r = --m_ref;
    if (r == 0) delete this;
    return r;
}
STDMETHODIMP EdgeFlowFilter::GetClassID(CLSID* pClsID) { *pClsID = CLSID_EdgeFlowVCam; return S_OK; }
STDMETHODIMP EdgeFlowFilter::Stop() {
    EnterCriticalSection(&m_cs);
    m_pin->StopStreaming();
    m_state = State_Stopped;
    LeaveCriticalSection(&m_cs);
    return S_OK;
}
STDMETHODIMP EdgeFlowFilter::Pause() {
    EnterCriticalSection(&m_cs);
    if (m_state == State_Stopped) m_pin->StartStreaming();
    m_state = State_Paused;
    LeaveCriticalSection(&m_cs);
    return S_OK;
}
STDMETHODIMP EdgeFlowFilter::Run(REFERENCE_TIME) {
    EnterCriticalSection(&m_cs);
    if (m_state == State_Stopped) m_pin->StartStreaming();
    m_state = State_Running;
    LeaveCriticalSection(&m_cs);
    return S_OK;
}
STDMETHODIMP EdgeFlowFilter::GetState(DWORD, FILTER_STATE* State) { *State = m_state; return S_OK; }
STDMETHODIMP EdgeFlowFilter::SetSyncSource(IReferenceClock* pClock) {
    if (m_clock) m_clock->Release();
    m_clock = pClock;
    if (m_clock) m_clock->AddRef();
    return S_OK;
}
STDMETHODIMP EdgeFlowFilter::GetSyncSource(IReferenceClock** pClock) {
    *pClock = m_clock;
    if (m_clock) m_clock->AddRef();
    return S_OK;
}
STDMETHODIMP EdgeFlowFilter::EnumPins(IEnumPins** ppEnum) { *ppEnum = new EdgeFlowEnumPins(m_pin); return S_OK; }
STDMETHODIMP EdgeFlowFilter::FindPin(LPCWSTR Id, IPin** ppPin) {
    if (Id && wcscmp(Id, L"Capture") == 0) { *ppPin = m_pin; m_pin->AddRef(); return S_OK; }
    *ppPin = nullptr;
    return VFW_E_NOT_FOUND;
}
STDMETHODIMP EdgeFlowFilter::QueryFilterInfo(FILTER_INFO* pInfo) {
    wcsncpy_s(pInfo->achName, kFilterName, _TRUNCATE);
    pInfo->pGraph = m_graph;
    if (m_graph) m_graph->AddRef();
    return S_OK;
}
STDMETHODIMP EdgeFlowFilter::JoinFilterGraph(IFilterGraph* pGraph, LPCWSTR) { m_graph = pGraph; return S_OK; }
STDMETHODIMP EdgeFlowFilter::QueryVendorInfo(LPWSTR* pVendorInfo) {
    *pVendorInfo = (LPWSTR)CoTaskMemAlloc(64);
    wcscpy_s(*pVendorInfo, 32, L"EdgeFlow 2.0");
    return S_OK;
}

// EdgeFlowPin implementation
EdgeFlowPin::EdgeFlowPin(EdgeFlowFilter* parent) : m_parent(parent) {
    BuildYuy2MediaType(&m_mt, m_width, m_height, m_fps);
}
EdgeFlowPin::~EdgeFlowPin() {
    StopStreaming();
    if (m_mt.pbFormat) CoTaskMemFree(m_mt.pbFormat);
}

STDMETHODIMP EdgeFlowPin::QueryInterface(REFIID riid, void** ppv) {
    if (riid == IID_IUnknown || riid == IID_IPin) { *ppv = static_cast<IPin*>(this); AddRef(); return S_OK; }
    if (riid == IID_IAMStreamConfig) { *ppv = static_cast<IAMStreamConfig*>(this); AddRef(); return S_OK; }
    if (riid == IID_IKsPropertySet) { *ppv = static_cast<IKsPropertySet*>(this); AddRef(); return S_OK; }
    *ppv = nullptr;
    return E_NOINTERFACE;
}
STDMETHODIMP_(ULONG) EdgeFlowPin::AddRef() { return m_parent->AddRef(); }
STDMETHODIMP_(ULONG) EdgeFlowPin::Release() { return m_parent->Release(); }

HRESULT EdgeFlowPin::BuildYuy2MediaType(AM_MEDIA_TYPE* pmt, int w, int h, int fps) {
    ZeroMemory(pmt, sizeof(AM_MEDIA_TYPE));
    auto* vih = (VIDEOINFOHEADER*)CoTaskMemAlloc(sizeof(VIDEOINFOHEADER));
    ZeroMemory(vih, sizeof(VIDEOINFOHEADER));
    vih->AvgTimePerFrame = 10000000LL / fps;
    vih->bmiHeader.biSize = sizeof(BITMAPINFOHEADER);
    vih->bmiHeader.biWidth = w;
    vih->bmiHeader.biHeight = h;
    vih->bmiHeader.biPlanes = 1;
    vih->bmiHeader.biBitCount = 16;
    vih->bmiHeader.biCompression = MAKEFOURCC('Y', 'U', 'Y', '2');
    vih->bmiHeader.biSizeImage = w * h * 2;

    pmt->majortype = MEDIATYPE_Video;
    pmt->subtype = MEDIASUBTYPE_YUY2;
    pmt->bFixedSizeSamples = TRUE;
    pmt->lSampleSize = w * h * 2;
    pmt->formattype = FORMAT_VideoInfo;
    pmt->cbFormat = sizeof(VIDEOINFOHEADER);
    pmt->pbFormat = (BYTE*)vih;
    return S_OK;
}

STDMETHODIMP EdgeFlowPin::Connect(IPin* pReceivePin, const AM_MEDIA_TYPE* pmt) {
    if (!pReceivePin) return E_POINTER;
    if (m_connected) return VFW_E_ALREADY_CONNECTED;
    AM_MEDIA_TYPE useMt{};
    if (pmt) {
        if (pmt->subtype != MEDIASUBTYPE_YUY2) return VFW_E_TYPE_NOT_ACCEPTED;
        BuildYuy2MediaType(&useMt, m_width, m_height, m_fps);
    } else {
        BuildYuy2MediaType(&useMt, m_width, m_height, m_fps);
    }
    HRESULT hr = pReceivePin->ReceiveConnection(this, &useMt);
    if (FAILED(hr)) { CoTaskMemFree(useMt.pbFormat); return hr; }

    IMemInputPin* memInput = nullptr;
    hr = pReceivePin->QueryInterface(IID_IMemInputPin, (void**)&memInput);
    if (FAILED(hr)) { CoTaskMemFree(useMt.pbFormat); return hr; }

    IMemAllocator* alloc = nullptr;
    ALLOCATOR_PROPERTIES req{}, actual{};
    req.cBuffers = 2;
    req.cbBuffer = m_width * m_height * 2;
    req.cbAlign = 1;
    if (SUCCEEDED(memInput->GetAllocator(&alloc)) && alloc) {
        alloc->SetProperties(&req, &actual);
        alloc->Commit();
        alloc->Release();
    }
    CoTaskMemFree(useMt.pbFormat);
    m_connected = pReceivePin; m_connected->AddRef();
    m_memInput = memInput;
    return S_OK;
}
STDMETHODIMP EdgeFlowPin::ReceiveConnection(IPin*, const AM_MEDIA_TYPE*) { return E_UNEXPECTED; }
STDMETHODIMP EdgeFlowPin::Disconnect() {
    if (m_memInput) { m_memInput->Release(); m_memInput = nullptr; }
    if (m_connected) { m_connected->Release(); m_connected = nullptr; }
    return S_OK;
}
STDMETHODIMP EdgeFlowPin::ConnectedTo(IPin** pPin) {
    if (!m_connected) { *pPin = nullptr; return VFW_E_NOT_CONNECTED; }
    *pPin = m_connected; m_connected->AddRef(); return S_OK;
}
STDMETHODIMP EdgeFlowPin::ConnectionMediaType(AM_MEDIA_TYPE* pmt) {
    if (!m_connected) return VFW_E_NOT_CONNECTED;
    return BuildYuy2MediaType(pmt, m_width, m_height, m_fps);
}
STDMETHODIMP EdgeFlowPin::QueryPinInfo(PIN_INFO* pInfo) {
    pInfo->pFilter = m_parent; m_parent->AddRef();
    pInfo->dir = PINDIR_OUTPUT;
    wcscpy_s(pInfo->achName, L"Capture");
    return S_OK;
}
STDMETHODIMP EdgeFlowPin::QueryDirection(PIN_DIRECTION* pPinDir) { *pPinDir = PINDIR_OUTPUT; return S_OK; }
STDMETHODIMP EdgeFlowPin::QueryId(LPWSTR* Id) {
    *Id = (LPWSTR)CoTaskMemAlloc(32);
    wcscpy_s(*Id, 16, L"Capture");
    return S_OK;
}
STDMETHODIMP EdgeFlowPin::QueryAccept(const AM_MEDIA_TYPE* pmt) {
    return (pmt && pmt->majortype == MEDIATYPE_Video && pmt->subtype == MEDIASUBTYPE_YUY2) ? S_OK : S_FALSE;
}
STDMETHODIMP EdgeFlowPin::EnumMediaTypes(IEnumMediaTypes** ppEnum) { *ppEnum = new EdgeFlowEnumMT(this); return S_OK; }
STDMETHODIMP EdgeFlowPin::QueryInternalConnections(IPin**, ULONG*) { return E_NOTIMPL; }

STDMETHODIMP EdgeFlowPin::SetFormat(AM_MEDIA_TYPE* pmt) {
    if (pmt && pmt->formattype == FORMAT_VideoInfo && pmt->pbFormat) {
        auto* vih = (VIDEOINFOHEADER*)pmt->pbFormat;
        m_width = vih->bmiHeader.biWidth;
        m_height = abs(vih->bmiHeader.biHeight);
    }
    return S_OK;
}
STDMETHODIMP EdgeFlowPin::GetFormat(AM_MEDIA_TYPE** ppmt) {
    *ppmt = (AM_MEDIA_TYPE*)CoTaskMemAlloc(sizeof(AM_MEDIA_TYPE));
    return BuildYuy2MediaType(*ppmt, m_width, m_height, m_fps);
}
STDMETHODIMP EdgeFlowPin::GetNumberOfCapabilities(int* piCount, int* piSize) {
    *piCount = 1;
    *piSize = sizeof(VIDEO_STREAM_CONFIG_CAPS);
    return S_OK;
}
STDMETHODIMP EdgeFlowPin::GetStreamCaps(int iIndex, AM_MEDIA_TYPE** ppmt, BYTE* pSCC) {
    if (iIndex != 0) return S_FALSE;
    *ppmt = (AM_MEDIA_TYPE*)CoTaskMemAlloc(sizeof(AM_MEDIA_TYPE));
    BuildYuy2MediaType(*ppmt, m_width, m_height, m_fps);
    ZeroMemory(pSCC, sizeof(VIDEO_STREAM_CONFIG_CAPS));
    auto* caps = (VIDEO_STREAM_CONFIG_CAPS*)pSCC;
    caps->guid = FORMAT_VideoInfo;
    caps->MinOutputSize = { m_width, m_height };
    caps->MaxOutputSize = { m_width, m_height };
    caps->MinFrameInterval = 10000000LL / m_fps;
    caps->MaxFrameInterval = 10000000LL / 15;
    return S_OK;
}
STDMETHODIMP EdgeFlowPin::Get(REFGUID guidPropSet, DWORD dwPropID, LPVOID, DWORD, LPVOID pPropData, DWORD cbPropData, DWORD* pcbReturned) {
    if (guidPropSet == AMPROPSETID_Pin && dwPropID == AMPROPERTY_PIN_CATEGORY) {
        if (pcbReturned) *pcbReturned = sizeof(GUID);
        if (cbPropData >= sizeof(GUID)) { *(GUID*)pPropData = PIN_CATEGORY_CAPTURE; return S_OK; }
        return HRESULT_FROM_WIN32(ERROR_MORE_DATA);
    }
    return E_PROP_SET_UNSUPPORTED;
}
STDMETHODIMP EdgeFlowPin::QuerySupported(REFGUID guidPropSet, DWORD dwPropID, DWORD* pTypeSupport) {
    if (guidPropSet == AMPROPSETID_Pin && dwPropID == AMPROPERTY_PIN_CATEGORY) {
        if (pTypeSupport) *pTypeSupport = KSPROPERTY_SUPPORT_GET;
        return S_OK;
    }
    return E_PROP_SET_UNSUPPORTED;
}

void EdgeFlowPin::StartStreaming() {
    if (m_running.exchange(true)) return;
    m_thread = CreateThread(nullptr, 0, StreamThreadProc, this, 0, nullptr);
}
void EdgeFlowPin::StopStreaming() {
    if (!m_running.exchange(false)) return;
    if (m_thread) { WaitForSingleObject(m_thread, 1500); CloseHandle(m_thread); m_thread = nullptr; }
}
DWORD WINAPI EdgeFlowPin::StreamThreadProc(LPVOID param) {
    static_cast<EdgeFlowPin*>(param)->StreamLoop();
    return 0;
}

void EdgeFlowPin::StreamLoop() {
    IMemAllocator* alloc = nullptr;
    if (m_memInput) m_memInput->GetAllocator(&alloc);
    HANDLE hMap = OpenFileMappingW(FILE_MAP_READ, FALSE, kShmName);
    const uint8_t* shmBase = hMap ? (const uint8_t*)MapViewOfFile(hMap, FILE_MAP_READ, 0, 0, kShmTotalSize) : nullptr;
    HANDLE hEvt = OpenEventW(SYNCHRONIZE, FALSE, kEventName);

    REFERENCE_TIME rt = 0;
    const REFERENCE_TIME step = 10000000LL / m_fps;
    uint32_t tick = 0;

    while (m_running.load()) {
        if (hEvt) WaitForSingleObject(hEvt, 16);
        else Sleep(16);

        if (!m_memInput || !alloc) continue;
        IMediaSample* sample = nullptr;
        if (FAILED(alloc->GetBuffer(&sample, nullptr, nullptr, 0)) || !sample) continue;

        BYTE* dst = nullptr;
        long maxLen = sample->GetSize();
        long frameBytes = m_width * m_height * 2;
        if (SUCCEEDED(sample->GetPointer(&dst)) && dst && maxLen >= frameBytes) {
            bool copied = false;
            if (shmBase) {
                const auto* hdr = reinterpret_cast<const VCamSharedHeader*>(shmBase);
                if (hdr->magic == kVcamMagic && hdr->frame_seq.load(std::memory_order_acquire) > 0) {
                    uint32_t slot = hdr->active_slot.load(std::memory_order_acquire) & 1;
                    const uint8_t* src = shmBase + kShmHeaderSize + slot * kMaxFrameBytes;
                    memcpy(dst, src, frameBytes);
                    copied = true;
                }
            }
            if (!copied) {
                // Standby pattern (animated YUY2 gradient) when waiting for phone stream
                uint8_t yVal = (uint8_t)(24 + (tick % 40));
                for (long i = 0; i < frameBytes; i += 4) {
                    dst[i] = yVal; dst[i + 1] = 128; dst[i + 2] = yVal; dst[i + 3] = 128;
                }
            }
            sample->SetActualDataLength(frameBytes);
            REFERENCE_TIME end = rt + step;
            sample->SetTime(&rt, &end);
            sample->SetSyncPoint(TRUE);
            m_memInput->Receive(sample);
            rt = end;
            tick++;
        }
        sample->Release();
    }

    if (hEvt) CloseHandle(hEvt);
    if (shmBase) UnmapViewOfFile(shmBase);
    if (hMap) CloseHandle(hMap);
    if (alloc) alloc->Release();
}

// Class Factory & COM Registration
class EdgeFlowClassFactory final : public IClassFactory {
public:
    STDMETHODIMP QueryInterface(REFIID riid, void** ppv) override {
        if (riid == IID_IUnknown || riid == IID_IClassFactory) { *ppv = this; AddRef(); return S_OK; }
        *ppv = nullptr; return E_NOINTERFACE;
    }
    STDMETHODIMP_(ULONG) AddRef() override { return ++m_ref; }
    STDMETHODIMP_(ULONG) Release() override { ULONG r = --m_ref; if (r == 0) delete this; return r; }
    STDMETHODIMP CreateInstance(IUnknown* pUnkOuter, REFIID riid, void** ppv) override {
        if (pUnkOuter) return CLASS_E_NOAGGREGATION;
        auto* f = new EdgeFlowFilter();
        HRESULT hr = f->QueryInterface(riid, ppv);
        f->Release();
        return hr;
    }
    STDMETHODIMP LockServer(BOOL fLock) override { if (fLock) ++g_dllRefCount; else --g_dllRefCount; return S_OK; }
private:
    std::atomic<ULONG> m_ref{1};
};

BOOL APIENTRY DllMain(HMODULE hModule, DWORD reason, LPVOID) {
    if (reason == DLL_PROCESS_ATTACH) { g_hModule = hModule; DisableThreadLibraryCalls(hModule); }
    return TRUE;
}

STDAPI DllGetClassObject(REFCLSID rclsid, REFIID riid, void** ppv) {
    if (rclsid != CLSID_EdgeFlowVCam) return CLASS_E_CLASSNOTAVAILABLE;
    auto* cf = new EdgeFlowClassFactory();
    HRESULT hr = cf->QueryInterface(riid, ppv);
    cf->Release();
    return hr;
}

STDAPI DllCanUnloadNow() { return (g_dllRefCount.load() == 0) ? S_OK : S_FALSE; }

STDAPI DllRegisterServer() {
    wchar_t path[MAX_PATH]{};
    GetModuleFileNameW(g_hModule, path, MAX_PATH);
    CoInitialize(nullptr);
    IFilterMapper2* mapper = nullptr;
    HRESULT hr = CoCreateInstance(CLSID_FilterMapper2, nullptr, CLSCTX_INPROC_SERVER, IID_IFilterMapper2, (void**)&mapper);
    if (SUCCEEDED(hr) && mapper) {
        REGFILTER2 rf2{};
        rf2.dwVersion = 1;
        rf2.dwMerit = MERIT_DO_NOT_USE;
        rf2.cPins = 1;
        REGFILTERPINS pin{};
        pin.strName = const_cast<LPWSTR>(L"Capture");
        pin.bOutput = TRUE;
        REGPINTYPES mt{ &MEDIATYPE_Video, &MEDIASUBTYPE_YUY2 };
        pin.nMediaTypes = 1;
        pin.lpMediaType = &mt;
        rf2.rgPins = &pin;
        hr = mapper->RegisterFilter(CLSID_EdgeFlowVCam, kFilterName, nullptr, &CLSID_VideoInputDeviceCategory, kFilterName, &rf2);
        mapper->Release();
    }
    // Also write InprocServer32 under HKCU\Software\Classes\CLSID for non-admin registration
    wchar_t clsidStr[64]{};
    StringFromGUID2(CLSID_EdgeFlowVCam, clsidStr, 64);
    wchar_t keyPath[256]{};
    wsprintfW(keyPath, L"Software\\Classes\\CLSID\\%s\\InprocServer32", clsidStr);
    HKEY hKey = nullptr;
    if (RegCreateKeyExW(HKEY_CURRENT_USER, keyPath, 0, nullptr, 0, KEY_WRITE, nullptr, &hKey, nullptr) == ERROR_SUCCESS) {
        RegSetValueExW(hKey, nullptr, 0, REG_SZ, (const BYTE*)path, (DWORD)((wcslen(path) + 1) * sizeof(wchar_t)));
        const wchar_t* model = L"Both";
        RegSetValueExW(hKey, L"ThreadingModel", 0, REG_SZ, (const BYTE*)model, (DWORD)((wcslen(model) + 1) * sizeof(wchar_t)));
        RegCloseKey(hKey);
    }
    CoUninitialize();
    return hr;
}

STDAPI DllUnregisterServer() {
    CoInitialize(nullptr);
    IFilterMapper2* mapper = nullptr;
    if (SUCCEEDED(CoCreateInstance(CLSID_FilterMapper2, nullptr, CLSCTX_INPROC_SERVER, IID_IFilterMapper2, (void**)&mapper)) && mapper) {
        mapper->UnregisterFilter(&CLSID_VideoInputDeviceCategory, kFilterName, CLSID_EdgeFlowVCam);
        mapper->Release();
    }
    CoUninitialize();
    return S_OK;
}

