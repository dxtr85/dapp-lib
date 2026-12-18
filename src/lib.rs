use crate::chopcast::handle_chopcast;
use crate::chopper::chopping_task;
use crate::chopper::ChopData;
use crate::content::data_to_link;
use crate::message::MAX_AVAIL_APP_MSG_ID;
use crate::prelude::Manifest;
use crate::prelude::SyncRequirements;
use crate::search::SearchMsg;
use crate::search::SwarmLink;
use crate::storage::load_first_pages_from_disk;
use crate::storage::store_first_pages_on_disk;
use crate::storage::write_datastore_to_disk;
use crate::storage::StorageCondition;
use crate::sync_message::serialize_requests;
use std::array;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
mod app_type;
mod chopcast;
mod chopper;
mod config;
mod content;
mod data;
mod datastore;
mod error;
mod manager;
mod manifest;
mod message;
mod registry;
mod search;
mod storage;
mod sync_message;
use app_type::AppType;
// use async_std::fs::create_dir_all;
use smol::fs::create_dir_all;
use smol::spawn;
// use async_std::path::PathBuf;
// use async_std::task::yield_now;
use message::ChangeContentOperation;
use search::Hit;
use smol::future::yield_now;
use smol::Executor;
use std::collections::HashMap;
use std::collections::HashSet;
use storage::load_content_from_disk;
use storage::should_store_content_on_disk;
use storage::store_content_on_disk;
use storage::store_data_on_disk;
use storage::StoragePolicy;
use sync_message::deserialize_requests;
use sync_message::SyncRequest;
use sync_message::SyncResponse;

use crate::content::double_hash;
use crate::search::serve_search_engine;
pub use config::Configuration;
use content::ContentTree;
use content::DataType;
use content::{Content, ContentID};
pub use data::Data;
use datastore::Datastore;
use error::AppError;
use gnome::prelude::*;
pub use manager::ApplicationManager;
use message::{SyncMessage, SyncMessageType};
use registry::ChangeRegistry;
use smol::channel as achannel;
use smol::channel::Receiver as AReceiver;
use smol::channel::Sender as ASender;
use smol::Timer;
use storage::read_datastore_from_disk;

const SYNC_REQUEST: u8 = 245;
const SYNC_RESPONSE: u8 = 243;

pub mod prelude {
    pub use crate::app_type::AppType;
    pub use crate::chopper::{chopping_task, extract_chop_data, ChopData, Chopper, Chops};
    pub use crate::config::read_storage_rules_from_file;
    pub use crate::config::write_storage_rules_to_file;
    pub use crate::content::{
        data_to_link, double_hash, Content, ContentID, ContentTree, DataType, Description,
        TransformInfo,
    };
    pub use crate::data::read_tags_and_header;
    pub use crate::data::Data;
    pub use crate::error::AppError;
    pub use crate::initialize;
    pub use crate::manifest::Manifest;
    pub use crate::manifest::Tag;
    pub use crate::message::SyncMessage;
    pub use crate::message::SyncMessageType;
    pub use crate::message::SyncRequirements;
    pub use crate::search::Hit;
    pub use crate::storage::load_content_from_disk;
    pub use crate::storage::load_first_pages_from_disk;
    pub use crate::storage::read_datastore_from_disk;
    pub use crate::storage::store_first_pages_on_disk;
    pub use crate::storage::StorageCondition;
    pub use crate::storage::StoragePolicy;
    pub use crate::AppDefinedMsg;
    pub use crate::ApplicationData;
    pub use crate::ApplicationManager;
    pub use crate::Configuration;
    pub use crate::LibRequest;
    pub use crate::ToApp;
    pub use gnome::prelude::sha_hash;
    pub use gnome::prelude::ByteSet;
    pub use gnome::prelude::CapabiLeaf;
    pub use gnome::prelude::Capabilities;
    pub use gnome::prelude::CastData;
    pub use gnome::prelude::CastID;
    pub use gnome::prelude::GnomeId;
    pub use gnome::prelude::Nat;
    pub use gnome::prelude::NetworkSettings;
    pub use gnome::prelude::Policy;
    pub use gnome::prelude::PortAllocationRule;
    pub use gnome::prelude::Requirement;
    pub use gnome::prelude::SwarmID;
    pub use gnome::prelude::SwarmName;
    pub use gnome::prelude::SyncData;
    pub use gnome::prelude::ToGnome;
    pub use gnome::prelude::Transport;
}

#[derive(Debug, Clone)]
pub struct AppDefinedMsg {
    m_type: u8,
    c_id: u16,
    d_id: u16,
    data: Data,
}
impl AppDefinedMsg {
    pub fn new(
        m_type: u8,
        c_id: ContentID,
        d_id: u16,
        data: Data,
    ) -> Result<Self, (u8, ContentID, u16, Data)> {
        if m_type > MAX_AVAIL_APP_MSG_ID {
            eprintln!("Can not build AppDefinedMsg, max_id:{MAX_AVAIL_APP_MSG_ID}");
            Err((m_type, c_id, d_id, data))
        } else {
            Ok(AppDefinedMsg {
                m_type,
                c_id,
                d_id,
                data,
            })
        }
    }
    pub fn m_type(&self) -> u8 {
        self.m_type
    }
    pub fn c_id(&self) -> u16 {
        self.c_id
    }
    pub fn d_id(&self) -> u16 {
        self.d_id
    }
    pub fn data(self) -> Data {
        self.data
    }
}
#[derive(Debug)]
pub enum ToApp {
    ActiveSwarm(SwarmName, SwarmID), //TODO: send Vec<Data> from CID=0(Manifest)
    Neighbors(SwarmID, Vec<GnomeId>),
    NeighborLeft(SwarmID, GnomeId),
    NewContent(SwarmID, ContentID, DataType, Data),
    ContentChanged(SwarmID, ContentID, DataType, Option<Data>),
    ReadSuccess(SwarmID, SwarmName, ContentID, DataType, u16, Vec<Data>),
    ReadError(SwarmID, ContentID, AppError),
    ReadInProgress(SwarmID, ContentID),
    GetCIDsForTags(SwarmID, GnomeId, Vec<u8>, Vec<(ContentID, Data)>),
    FirstPages(SwarmID, Vec<(ContentID, DataType, Data)>),
    // MyPublicIPs(Vec<(IpAddr, u16, Nat, (PortAllocationRule, i8))>),
    MyPublicIPs(Vec<NetworkSettings>),
    NameToIDMapping(HashMap<SwarmName, (SwarmID, Option<AppType>)>),
    AllNeighborsGone,
    Disconnected(bool, SwarmID, SwarmName), //bool indicates if we try to reconnect
    SearchQueries(Vec<(String, usize)>),
    SearchResults(String, bool, Vec<Hit>), // bool = is_permanent
    // SwitchToApp(AppType, SwarmID, SwarmName),
    RunningPolicies(Vec<(Policy, Requirement)>),
    RunningCapabilities(Vec<(Capabilities, Vec<GnomeId>)>),
    RunningByteSets(Vec<(u8, ByteSet)>),
    HeapData(SwarmID, AppDefinedMsg, GnomeId),
    HeapEmpty(SwarmID),
    ChoppingDone(SwarmID, CastID, CastID, Vec<(u8, u8, u64)>), //TODO: build a structure for a more user friendly presentation
    CustomNeighborRequest(SwarmID, GnomeId, u8, CastData),
    CustomNeighborResponse(SwarmID, GnomeId, u8, CastData),
    PolicyNotMet(SwarmID, SyncMessageType, Data),
    BCastOrigin(SwarmID, CastID, ASender<CastData>, AReceiver<CastData>),
    MCastOrigin(SwarmID, CastID, ASender<CastData>, AReceiver<CastData>),
    BCast(SwarmID, CastID, AReceiver<CastData>),
    MCast(SwarmID, CastID, AReceiver<CastData>),
    Quit,
}

pub enum ToAppMgr {
    GetCIDsForTags(SwarmID, GnomeId, Vec<u8>, Vec<(ContentID, Data)>),
    CIDsForTag(SwarmID, GnomeId, u8, ContentID, Data),
    ContentLoadedFromDisk(SwarmID, ContentID, DataType, Data),
    ContentRequestedFromNeighbor(SwarmID, ContentID, DataType),
    BroadcastSend(SwarmID, CastID, CastData),
    MulticastSend(SwarmID, CastID, CastData),
    ChangeDiameter(SwarmID, u8),
    StartUnicast,
    StartBroadcast,
    EndBroadcast(CastID),
    SendToBCastSource(SwarmID, CastID, CastData),
    StartMulticast,
    EndMulticast(CastID),
    SendToMCastSource(SwarmID, CastID, CastData),
    SubscribeBroadcast(SwarmID, CastID),
    SubscribeMulticast(SwarmID, CastID),
    UnsubscribeBroadcast(SwarmID, CastID),
    UnsubscribeMulticast(SwarmID, CastID),
    ListNeighbors,
    NeighborsListing(SwarmID, Vec<GnomeId>),
    ChangeContent(SwarmID, ContentID, DataType, Vec<Data>),
    AppendContent(SwarmID, DataType, Data),
    AppendMultipleContents(SwarmID, Vec<(DataType, u64)>),
    AppendData(SwarmID, ContentID, Data),
    RemoveData(SwarmID, ContentID, u16),
    UpdateData(SwarmID, ContentID, u16, Data),
    AppDefined(SwarmID, AppDefinedMsg),
    ContentAdded(SwarmID, ContentID, DataType, Data),
    ContentChanged(SwarmID, ContentID, DataType, Option<Data>),
    TransformLinkRequest(Box<SyncData>),
    ProvideGnomeToSwarmMapping,
    SwapNewSwarm(Option<(SwarmName, SwarmID)>), //TODO: process inside AppMgr
    QueryForNeighboringSwarms(Option<SwarmID>), // SwarmID should not be queried
    TimeoutOver(TimeoutType),
    StorageNeighbors(Vec<(GnomeId, NetworkSettings)>),
    StartNewSwarm(AppType, SwarmName),
    Quit,
    // TODO: move above into below
    FromGMgr(FromGnomeManager),
    FromApp(LibRequest),
    SearchSummary(Vec<(SwarmName, Vec<ContentID>)>),
    FromDatastore(LibResponse),
    NoOp,
}

#[derive(Debug)]
pub enum LibRequest {
    ReadAllPages(SwarmID, ContentID),
    ReadPagesRange(SwarmID, ContentID, u16, u16),
    CancelRead(SwarmID, ContentID, DataType),
    ReadDataGlobal(SwarmName, ContentID),
    ReadFirstPages(SwarmID, Option<(ContentID, ContentID)>),
    Search(String),
    RemoveSearch(String),
    ListSearches,
    GetSearchResults(String),
    SetSearchPermanentFlag(String, bool),
    SetActiveApp(SwarmName),
    ProvidePublicIPs,
    RunningPolicies(SwarmName),
    RunningCapabilities(SwarmName),
    RunningByteSets(SwarmName),
    SetRunningPolicy(SwarmName, Policy, Requirement),
    SetRunningCapability(SwarmName, Capabilities, Vec<GnomeId>),
    SetRunningByteSet(SwarmName, u8, ByteSet),
    CustomNeighborRequest(SwarmName, GnomeId, u8, CastData),
    CustomNeighborResponse(SwarmName, GnomeId, u8, CastData),
    SetHeapAutoForward(SwarmID, bool),
    PeekHeap(SwarmID),
    PopHeap(SwarmID),
    NewStoragePolicy(Vec<(StorageCondition, StoragePolicy)>),
    SetPinned(SwarmID, bool),
    ChopFile(
        SwarmID,
        PathBuf,
        ASender<CastData>,
        ASender<CastData>,
        CastID,
        CastID,
    ),
    StoreChopData(SwarmID, Vec<ChopData>),
    HandleChopCast(SwarmID, AReceiver<CastData>),
}
#[derive(Debug)]
pub enum LibResponse {
    AppType(SwarmID, SwarmName, Option<AppType>),
    SwarmSynced(SwarmID),
    SwarmSyncedExt(SwarmID, SwarmName, u64, ASender<ToAppData>),
    FirstPages(SwarmID, Vec<(ContentID, DataType, Data)>),
    ReadSuccess(
        SwarmID,
        SwarmName,
        ContentID,
        DataType,
        u16,
        bool,
        Vec<Data>,
    ),
    ReadError(SwarmID, ContentID, AppError),
    DownloadingPages(SwarmID, ContentID, DataType),
    AuditResult(SwarmID, usize, usize, u8),
    HeapData(SwarmID, AppDefinedMsg, GnomeId),
    HeapEmpty(SwarmID),
    PolicyNotMet(SwarmID, SyncMessageType, Data),
    ChoppingDone(SwarmID, CastID, CastID, Vec<Data>),
    CustomNeighborRequest(SwarmID, GnomeId, u8, CastData),
    CustomNeighborResponse(SwarmID, GnomeId, u8, CastData),
}
#[derive(Debug, Clone)]
pub enum TimeoutType {
    Cooldown,
    NewSwarmsAvailable,
    PeriodicalCheckForNewSwarms,
    AddToWaitList(SwarmName),
    HasNeighbors,
    AuditMemoryForSwarm(SwarmID, SwarmName),
    IsSwarmSynced(SwarmID, SwarmName),
    AuditReads,
}

#[derive(Debug, Copy, Clone)]
pub enum Requestor {
    App,
    Search,
    // Manager,
}

#[derive(Debug)]
pub enum ToAppData {
    // AppType,
    Response(GnomeToApp),
    ReadAllPages(Requestor, ContentID),
    ReadPagesRange(Requestor, ContentID, u16, u16),
    ReadNextChunk(Requestor, ContentID, u16),
    ReadCancel(ContentID),
    ReadRefresh(Vec<(ContentID, DataType)>),
    SendFirstPage(GnomeId, ContentID, Data),
    ReadAllFirstPages(Requestor, Option<(ContentID, ContentID)>),
    BroadcastSend(CastID, CastData),
    MulticastSend(CastID, CastData),
    StartUnicast,
    StartMulticast,
    StartBroadcast,
    EndBroadcast(CastID),
    EndMulticast(CastID),
    SubscribeBroadcast(CastID),
    SubscribeMulticast(CastID),
    UnsubscribeBroadcast(CastID),
    UnsubscribeMulticast(CastID),
    SendToBCastSource(CastID, CastData),
    SendToMCastSource(CastID, CastData),
    ListNeighbors,
    SwarmReady(SwarmName, bool), //bool indicates whether or not we are founder
    BCastOrigin(SwarmID, CastID, ASender<CastData>, AReceiver<CastData>),
    BCast(SwarmID, CastID, AReceiver<CastData>),
    MCastOrigin(SwarmID, CastID, ASender<CastData>, AReceiver<CastData>),
    MCast(SwarmID, CastID, AReceiver<CastData>),
    ChangeContent(ContentID, DataType, Vec<Data>),
    ChangeDiameter(u8),
    UpdateData(ContentID, u16, Data),
    AppDefined(AppDefinedMsg),
    AppendContent(DataType, Data),
    AppendMultipleContents(Vec<(DataType, u64)>),
    AppendData(ContentID, Data),
    RemoveData(ContentID, u16),
    AppendShelledDatas(ContentID, Data, Vec<Data>),
    CustomRequest(u8, GnomeId, CastData),
    CustomResponse(u8, GnomeId, CastData),
    TransformLinkRequest(SyncData),
    TransformLink(GnomeId, SyncData),
    TimeoutSyncCheck,
    RunMemoryUseAudit(u8), //Request from Manager
    PartialAuditResult(u8, usize, ContentID, Vec<(ContentID, usize)>),
    PurgePagesFromMemory(usize, Vec<(ContentID, usize)>),
    RunningPoliciesReq,
    RunningCapabilitiesReq,
    RunningByteSetsReq,
    MyName(SwarmName),
    SetHeapAutoForward(bool),
    PeekHeap,
    PopHeap,
    PolicyNotMet(SyncData),
    PolicyNotMetRcfg(u8, SyncData),
    SetStoragePolicy(PathBuf, StoragePolicy, Vec<u16>),
    StoreChopData(Vec<ChopData>),
    HandleChopCast(AReceiver<CastData>),
    Terminate,
}
struct PartialHashes {
    missing_parts: HashSet<u16>,
    stored_parts: HashMap<u16, Data>,
}
impl PartialHashes {
    pub fn new(parts_count: u16) -> Self {
        let mut missing_parts = HashSet::with_capacity(parts_count as usize + 1);
        for i in 0..=parts_count {
            missing_parts.insert(i);
        }
        PartialHashes {
            missing_parts,
            stored_parts: HashMap::new(),
        }
    }
    pub fn add_part(&mut self, part_no: u16, data: Data) -> bool {
        if !data.is_empty() {
            if self.missing_parts.remove(&part_no) {
                self.stored_parts.insert(part_no, data);
            }
        }
        return self.missing_parts.is_empty();
    }
    pub fn data_vec(mut self) -> Vec<Data> {
        let len = self.stored_parts.len();
        let mut results = Vec::with_capacity(len);
        for p_n in 0..len as u16 {
            if let Some(data) = self.stored_parts.remove(&p_n) {
                results.push(data);
            } else {
                eprintln!("Part {} was not stored!", p_n);
                break;
            }
        }
        results
    }
}
struct ReadState {
    c_len: u16,
    requestor: Requestor,
    chunk_requested: u16,
    missing_pages: HashSet<u16>,
}
impl ReadState {
    // TODO:
    pub fn new(
        c_len: u16,
        requestor: Requestor,
        chunk_requested: u16,
        missing_pages: HashSet<u16>,
    ) -> Self {
        ReadState {
            c_len,
            requestor,
            chunk_requested,
            missing_pages,
        }
    }

    pub fn page_arrived_is_done(&mut self, p_id: u16) -> bool {
        self.missing_pages.remove(&p_id);
        self.missing_pages.is_empty()
    }

    pub fn what_is_missing(&self) -> Vec<u16> {
        self.missing_pages.clone().into_iter().collect()
    }

    pub fn next_chunk(&mut self, chunk_no: u16, pages_missing: HashSet<u16>) {
        self.chunk_requested = chunk_no;
        self.missing_pages = pages_missing;
    }
    pub fn is_last_chunk(&self) -> bool {
        self.c_len <= 64 * (1 + self.chunk_requested)
    }
}
// TODO: We need to define a way where we can update multiple Data of a given ContentID at once
// I.e. in a Catalog swarm we have defined a Tag, and now Manifest that was 1 Data with single
// byte in it becomes 4 Datas filled with bytes
// Procedure to write will be:
// 1. Update first Data
// 2. Extend given ContentID with Data shells containing only root hash of Data that is yet to
//    come. In case some of those Data is filled with all zeros, then we can send 0 as a hash
//    for that Data, in order not to send all zeros across the net.
// 3. For any Data initialized in previous point that is not all zeros send it in
//    a ChangeContent message (or it could be sent via broadcast since Datastore hash
//    will stay the samy. It was changed after point 2 was evaluated.)
// For some cases where all extended Data have their hashes equal to zero,
// point 3 can be skipped.

struct BigChunk(u8, u16);
impl BigChunk {
    fn next(&mut self) -> Option<Data> {
        if self.1 == 0 {
            return None;
        }
        let value = ((self.0 as u32 * self.1 as u32) % 255) as u8;
        self.1 -= 1;
        let data = Data::new(vec![value; 1024]).unwrap();
        Some(data)
    }
}

struct SwarmSwap {
    inquiry_cooldown: bool,
    query_list: Vec<SwarmID>,
    candidates: VecDeque<(SwarmID, SwarmName, GnomeId)>,
    scheduled_to_disconnect: HashSet<(SwarmName, SwarmID)>,
    leave_when_joined: Option<(SwarmName, (SwarmName, SwarmID))>,
    is_leaving_a_swarm: Option<(SwarmName, SwarmID)>,
    pending_new_swarms: Option<(SwarmID, HashSet<(SwarmName, GnomeId, bool)>)>,
}
impl SwarmSwap {
    pub fn new() -> Self {
        SwarmSwap {
            inquiry_cooldown: false,
            query_list: vec![],
            candidates: VecDeque::with_capacity(64),
            scheduled_to_disconnect: HashSet::new(),
            leave_when_joined: None,
            is_leaving_a_swarm: None,
            pending_new_swarms: None,
        }
    }
    pub fn has_candidates(&self) -> bool {
        !self.candidates.is_empty()
    }

    pub fn filter_out_candidates(&mut self, swarm_id: SwarmID) {
        let c_len = self.candidates.len();
        for _i in 0..c_len {
            if let Some((s_id, s_name, g_id)) = self.candidates.pop_front() {
                if s_id == swarm_id {
                    continue;
                }
                self.candidates.push_back((s_id, s_name, g_id));
            }
        }
    }
    pub fn not_a_candidate(&mut self, s_name: &SwarmName) {
        let c_len = self.candidates.len();
        for _i in 0..c_len {
            let (c_id, c_name, c_g_id) = self.candidates.pop_front().unwrap();
            if &c_name == s_name {
                eprintln!("Removing {} from candidates list.", s_name);
                continue;
            }
            self.candidates.push_back((c_id, c_name, c_g_id));
        }
    }

    pub fn next_candidate(&mut self) -> Option<(SwarmID, SwarmName, GnomeId)> {
        self.candidates.pop_front()
    }

    pub fn add_candidates(&mut self, new_candidates: Vec<(SwarmID, SwarmName, GnomeId)>) {
        for new_c in new_candidates.into_iter() {
            if !self.candidates.contains(&new_c) {
                self.candidates.push_front(new_c);
            }
        }
    }
    pub fn was_disconnect_planned(&mut self, disconnected_id: &(SwarmName, SwarmID)) -> bool {
        eprintln!("Was disconnecting of {} planned?", disconnected_id.0);
        self.scheduled_to_disconnect.take(disconnected_id).is_some()
    }
    pub fn schedule_to_disconnect(&mut self, id_to_be_disconnected: (SwarmName, SwarmID)) {
        eprintln!("Planning to disconnect {}", id_to_be_disconnected.0);
        self.scheduled_to_disconnect.insert(id_to_be_disconnected);
    }

    pub fn is_cooldown(&self) -> bool {
        self.inquiry_cooldown
    }
    pub fn set_cooldown(&mut self, new_value: bool) {
        self.inquiry_cooldown = new_value;
    }
    pub fn set_query_list(&mut self, new_value: Vec<SwarmID>) {
        self.query_list = new_value;
    }
    pub fn next_query_item(&mut self) -> Option<SwarmID> {
        self.query_list.pop()
    }
}
// fn parse_sync(sync_data: SyncData) -> AppMessage {}

pub async fn initialize<'a>(
    my_name_send: ASender<SwarmName>,
    executor: Arc<Executor<'a>>,    //use this executor everywhere,
    io_executor: Arc<Executor<'a>>, //or this one for io tasks,
    _terminator: ASender<()>, // send signal here, when user wants to quit and all processing is done
    to_user_send: ASender<ToApp>,
    to_app_mgr_send: ASender<ToAppMgr>,
    to_app_mgr_recv: AReceiver<ToAppMgr>,
    config_dir: PathBuf,
    mut neighbors: Vec<(GnomeId, NetworkSettings)>,
) {
    // TODO: neighbors contain also our own public IP, get rid of it!
    eprintln!("Storage neighbors: {:?}", neighbors);
    let config = Configuration::new(config_dir.clone());
    if let Some(ns) = config.neighbors.clone() {
        for n in ns {
            // if !neighbors.contains(&n) {
            eprintln!("Pushing config.neighbor");
            neighbors.push((GnomeId::any(), n));
            // }
        }
    }
    eprintln!("Storage root: {:?}", config.storage);
    // TODO: here we need to load neighbors from storage and provide it to
    // init function
    // let neighbors =
    // let (gmgr_send, gmgr_recv, my_id) = init(config_dir, config.neighbors);
    let bandwidth_per_swarm = config.upload_bandwidth / config.max_connected_swarms as u64;
    let c_ex = executor.clone();
    let c_io = io_executor.clone();
    // So we are running init within current thread now...
    let (gmgr_send, gmgr_recv, my_id) = init(
        c_ex,
        c_io,
        config_dir,
        Some(neighbors),
        bandwidth_per_swarm,
        config.listen_port,
        config.listen_port_ipv6,
    )
    .await;
    // let _ = my_name_send.send(my_id).await;

    let (to_search_engine_send, to_search_engine_recv) = achannel::unbounded();
    executor
        .spawn(serve_search_engine(
            config.search.clone(),
            to_user_send.clone(),
            to_app_mgr_send.clone(),
            to_search_engine_recv,
        ))
        .detach();
    let c_ex = executor.clone();
    let c_io = io_executor.clone();
    executor
        .spawn(serve_app_manager(
            c_ex,
            c_io,
            _terminator,
            config,
            gmgr_send,
            gmgr_recv,
            to_user_send,
            to_app_mgr_send,
            to_app_mgr_recv,
            to_search_engine_send,
        ))
        .detach();
    let mnsr = my_name_send.send(my_id).await;
    eprintln!("My name send res: {mnsr:?}");
}

async fn serve_app_manager<'a>(
    executor: Arc<Executor<'a>>,     //use this executor everywhere,
    _io_executor: Arc<Executor<'a>>, //use this executor everywhere,
    _terminator: ASender<()>, // send signal here, when user wants to quit and all processing is done
    mut config: Configuration,
    to_gnome_mgr: ASender<ToGnomeManager>,
    from_gnome_mgr: AReceiver<FromGnomeManager>,
    to_user: ASender<ToApp>,
    to_app_mgr: ASender<ToAppMgr>,
    to_app_mgr_recv: AReceiver<ToAppMgr>,
    to_search_enigne: ASender<SearchMsg>,
) {
    // TODO: AppMgr should hold state
    // We need to define a total number of Pages that can be stored in memory.
    // We assume every Page takes 1024 bytes, even if it does not, for ease of calculation.
    // We need to define maximum number of swarms we are subscribed to.
    // To define how many pages can be assignet to each swarm we divide total pages
    // by max swarms. Later this can be upgraded, but we need to have any mechanism in place.
    // We provide that number to every instance of app_data_service we spawn.
    // app_data_service can not exceed memory usage above provided threshold.
    eprintln!("Storage root, gmgr: {:?}", config.storage);
    // let message = from_gnome_mgr
    //     .recv()
    //     .await
    //     .expect("First message sent from gnome mgr has to be MyID");
    let mut my_name =
    //     if let FromGnomeManager::MyID(gnome_id) = message {
    //     gnome_id
    // } else {
    //     eprintln!("Received unexpected message: {:?}", message);
        SwarmName{founder:GnomeId(u64::MAX),name:format!("/")};
    // };
    // eprintln!("My-ID: {}", my_id);
    let mut app_mgr = ApplicationManager::new(
        my_name.founder,
        config.max_connected_swarms,
        config.storage.clone(),
        (to_gnome_mgr.clone(), to_user.clone(), to_app_mgr.clone()),
    );

    let mut has_neighbors = false;
    let mut own_swarm_started = false;
    let mut own_swarm_activated = false;
    let mut quit_application = false;
    let mut swarm_swap = SwarmSwap::new();
    let mut swarm_start_requested = None;
    executor
        .spawn(serve_gnome_mgr_requests(from_gnome_mgr, to_app_mgr.clone()))
        .detach();
    executor
        .spawn(start_cycling_timer(
            to_app_mgr.clone(),
            TimeoutType::AuditReads,
            Duration::from_secs(20),
        ))
        .detach();
    'outer: loop {
        // sleep(sleep_time).await;

        while let Ok(message) = to_app_mgr_recv.recv().await {
            eprint!(""); // It appears as if sometimes an async task gets skipped...
            match message {
                ToAppMgr::StorageNeighbors(ns) => {
                    let _ = to_gnome_mgr
                        .send(ToGnomeManager::StartListeningSwarm(ns))
                        .await;
                }
                ToAppMgr::BroadcastSend(s_id, c_id, c_data) => {
                    if let Some(sender) = app_mgr.app_data_store.get(&s_id) {
                        let _ = sender.send(ToAppData::BroadcastSend(c_id, c_data)).await;
                    }
                    // let _ = app_mgr
                    //     .active_app_data
                    //     .1
                    //     .send(ToAppData::BroadcastSend(c_id, c_data))
                    //     .await;
                }
                ToAppMgr::MulticastSend(s_id, c_id, c_data) => {
                    if let Some(sender) = app_mgr.app_data_store.get(&s_id) {
                        let _ = sender.send(ToAppData::MulticastSend(c_id, c_data)).await;
                    }
                    // let _ = app_mgr
                    //     .active_app_data
                    //     .1
                    //     .send(ToAppData::MulticastSend(c_id, c_data))
                    //     .await;
                }
                ToAppMgr::FromApp(LibRequest::Search(phrase)) => {
                    let _ = to_search_enigne.send(SearchMsg::AddQuery(phrase)).await;
                }
                ToAppMgr::FromApp(LibRequest::RemoveSearch(phrase)) => {
                    let _ = to_search_enigne.send(SearchMsg::DelQuery(phrase)).await;
                }
                ToAppMgr::FromApp(LibRequest::ListSearches) => {
                    let _ = to_search_enigne.send(SearchMsg::ListQueries).await;
                }
                ToAppMgr::FromApp(LibRequest::GetSearchResults(phrase)) => {
                    let _ = to_search_enigne.send(SearchMsg::GetResults(phrase)).await;
                }
                ToAppMgr::FromApp(LibRequest::SetSearchPermanentFlag(phrase, new_value)) => {
                    let _ = to_search_enigne
                        .send(SearchMsg::SetFlag(phrase, new_value))
                        .await;
                }
                ToAppMgr::FromApp(LibRequest::ReadPagesRange(s_id, c_id, p_start, p_end)) => {
                    if let Some(to_app_data) = app_mgr.app_data_store.get(&s_id) {
                        let _ = to_app_data
                            .send(ToAppData::ReadPagesRange(
                                Requestor::App,
                                c_id,
                                p_start,
                                p_end,
                            ))
                            .await;
                    }
                }
                ToAppMgr::FromApp(LibRequest::CancelRead(s_id, c_id, d_type)) => {
                    app_mgr.remove_read(s_id, c_id, d_type);
                    if let Some(to_app_data) = app_mgr.app_data_store.get(&s_id) {
                        let _ = to_app_data.send(ToAppData::ReadCancel(c_id)).await;
                    }
                }
                ToAppMgr::FromApp(LibRequest::ReadAllPages(s_id, c_id)) => {
                    eprintln!("Mgr got ReadAllPages({s_id}, {c_id})");
                    // TODO: make use of is_volatile
                    // For a given SwarmID there can only be one is_volatile
                    // read request ongoing.
                    // If a user sends second one, current one is being
                    // replaced by this new one.
                    // AppData should receive two mesagges:
                    // one to cancel previous read request,
                    // and another to start a new read.
                    //
                    // For non-volatile read requests there can be multiple
                    // such requests running all at once.
                    // Maybe we could set up a limit and in case it was
                    // reached, user would receive a ReadError repsonse
                    // informing him about that.
                    //
                    // For non-volatile requests AppMgr should store them for
                    // book-keeping. There should always be a timeout task
                    // running for those read requests.
                    // When AppMgr receives a Timeout notification for NVReads,
                    // it should ping all AppData tasks with a reminder to
                    // provide requested Contents.
                    //
                    // AppData should keep a list of currently running ReadData
                    // requests. When it receives a reminder from AppMgr,
                    // it checks that list to see what Pages are still missing.
                    // For those missing Pages it sends requests to Gnome.
                    //
                    // Pages should be sent back in chunks of 64. Once all
                    // of those chunks are collected, that part is being sent
                    // back to user with a flag indicating if this chunk is
                    // the last one.
                    //
                    // Once AppMgr sees that flag set to true, it clears
                    // given ContentID from currently run reads.
                    //

                    if let Some(to_app_data) = app_mgr.app_data_store.get(&s_id) {
                        let _ = to_app_data
                            .send(ToAppData::ReadAllPages(Requestor::App, c_id))
                            .await;
                        // TODO: fix this
                        // let dtype = DataType::from(1);
                        // if let Some((cc_sid, cc_cid, cc_dt)) =
                        // app_mgr.add_pending_read(s_id, c_id, is_volatile)
                        // {
                        //     if let Some(to_app_data) = app_mgr.app_data_store.get(&cc_sid) {
                        //         let _ = to_app_data.send(ToAppData::ReadCancel(cc_cid)).await;
                        //     }
                        // }
                    } else {
                        eprintln!("Could not find AppData for {s_id}");
                    }
                }
                ToAppMgr::FromApp(LibRequest::ReadDataGlobal(s_name, c_id)) => {
                    eprintln!("App sent ReadData request for {}-{}", s_name, c_id);
                    if let Some(s_id) = app_mgr.get_swarm_id(&s_name) {
                        if let Some(to_app_data) = app_mgr.app_data_store.get(&s_id) {
                            let _ = to_app_data
                                .send(ToAppData::ReadAllPages(Requestor::App, c_id))
                                .await;
                        } else {
                            eprintln!("Could not find sender for {}", s_name);
                        }
                    } else {
                        eprintln!("{} not attached to gnome", s_name);
                        //TODO: read from storage or request join
                    }
                }
                ToAppMgr::FromApp(LibRequest::ReadFirstPages(s_id, range_opt)) => {
                    if let Some(to_app_data) = app_mgr.app_data_store.get(&s_id) {
                        let _ = to_app_data
                            .send(ToAppData::ReadAllFirstPages(Requestor::App, range_opt))
                            .await;
                    }
                }
                ToAppMgr::FromApp(LibRequest::ProvidePublicIPs) => {
                    let _ = to_gnome_mgr.send(ToGnomeManager::ProvidePublicIPs).await;
                }
                ToAppMgr::FromApp(LibRequest::SetRunningPolicy(s_name, pol, req)) => {
                    let _ = to_gnome_mgr
                        .send(ToGnomeManager::SetRunningPolicy(s_name, pol, req))
                        .await;
                }
                ToAppMgr::FromApp(LibRequest::SetRunningCapability(s_name, cap, v_gids)) => {
                    let _ = to_gnome_mgr
                        .send(ToGnomeManager::SetRunningCapability(s_name, cap, v_gids))
                        .await;
                }
                ToAppMgr::FromApp(LibRequest::SetRunningByteSet(s_name, b_id, bset)) => {
                    let _ = to_gnome_mgr
                        .send(ToGnomeManager::SetRunningByteSet(s_name, b_id, bset))
                        .await;
                }
                ToAppMgr::FromApp(LibRequest::CustomNeighborRequest(
                    s_name,
                    g_id,
                    req_id,
                    data,
                )) => {
                    if req_id < SYNC_REQUEST {
                        let _ = to_gnome_mgr
                            .send(ToGnomeManager::CustomNeighborRequest(
                                s_name, g_id, req_id, data,
                            ))
                            .await;
                    } else {
                        eprintln!(
                            "Not sending CustomNeighReq{req_id}, max id = {}",
                            SYNC_REQUEST - 1
                        );
                    }
                }
                ToAppMgr::FromApp(LibRequest::CustomNeighborResponse(
                    s_name,
                    g_id,
                    req_id,
                    data,
                )) => {
                    if req_id < SYNC_RESPONSE {
                        let _ = to_gnome_mgr
                            .send(ToGnomeManager::CustomNeighborResponse(
                                s_name, g_id, req_id, data,
                            ))
                            .await;
                    } else {
                        eprintln!(
                            "Not sending CustomNeighResp{req_id}, id has to be < {SYNC_RESPONSE}"
                        );
                    }
                }
                ToAppMgr::FromApp(LibRequest::PeekHeap(s_id)) => {
                    if let Some(sender) = app_mgr.app_data_store.get(&s_id) {
                        let _ = sender.send(ToAppData::PeekHeap).await;
                    }
                }
                ToAppMgr::FromApp(LibRequest::SetHeapAutoForward(s_id, new_setting)) => {
                    if let Some(sender) = app_mgr.app_data_store.get(&s_id) {
                        let _ = sender
                            .send(ToAppData::SetHeapAutoForward(new_setting))
                            .await;
                    }
                }
                // ,
                ToAppMgr::FromApp(LibRequest::SetPinned(s_id, pin_setting)) => {
                    app_mgr.set_pinned(s_id, pin_setting);
                }
                ToAppMgr::FromApp(LibRequest::PopHeap(s_id)) => {
                    if let Some(sender) = app_mgr.app_data_store.get(&s_id) {
                        let _ = sender.send(ToAppData::PopHeap).await;
                    }
                }
                ToAppMgr::FromDatastore(LibResponse::FirstPages(s_id, first_pages)) => {
                    // match requestor {
                    //     Requestor::App => {
                    let _ = to_user.send(ToApp::FirstPages(s_id, first_pages)).await;
                    //     }
                    //     Requestor::Search => {
                    //         let _ = to_search_enigne
                    //             .send(SearchMsg::FirstPages(s_id, first_pages))
                    //             .await;
                    //     }
                    // }
                }
                ToAppMgr::FromDatastore(LibResponse::AuditResult(
                    s_id,
                    mem_used,
                    mem_avail,
                    time_period,
                )) => {
                    eprintln!("{} Memory Audit result: [{}:{}]", s_id, mem_used, mem_avail);
                    // start a timer for next audit
                    // If memory usage is below 50% we can keep doubling
                    // time period until we reach max of 32 minutes
                    // If usage is below 75% we step down by one order
                    // if it is above 75% we step down by two orders of magnitude
                    // but not lower than 1 minute
                    let usage_percentage = (100 * mem_used / mem_avail) as u16;
                    let time_until_next_audit = if usage_percentage <= 50 {
                        u8::min(32, time_period << 1)
                    } else if usage_percentage <= 75 {
                        u8::max(8, time_period >> 1)
                    } else {
                        u8::max(4, time_period >> 2)
                    };
                    if let Some(s_name) = app_mgr.get_name(s_id) {
                        if !quit_application {
                            executor
                                .spawn(start_a_timer(
                                    to_app_mgr.clone(),
                                    TimeoutType::AuditMemoryForSwarm(s_id, s_name),
                                    Duration::from_secs(60 * (time_until_next_audit as u64)),
                                ))
                                .detach();
                        }
                    }
                }
                ToAppMgr::FromApp(LibRequest::StoreChopData(s_id, ch_data)) => {
                    //TODO: find proper recipient & send
                    if let Some(sender) = app_mgr.app_data_store.get(&s_id) {
                        let _ = sender.send(ToAppData::StoreChopData(ch_data)).await;
                    }
                }
                ToAppMgr::FromApp(LibRequest::HandleChopCast(s_id, recv)) => {
                    if let Some(sender) = app_mgr.app_data_store.get(&s_id) {
                        let _ = sender.send(ToAppData::HandleChopCast(recv)).await;
                    }
                }
                ToAppMgr::FromDatastore(LibResponse::HeapData(s_id, app_msg, signed_by)) => {
                    eprintln!("AppMgr sending Heap Data to user",);
                    let _ = to_user
                        .send(ToApp::HeapData(s_id, app_msg, signed_by))
                        .await;
                }
                ToAppMgr::FromDatastore(LibResponse::HeapEmpty(s_id)) => {
                    eprintln!("AppMgr sending HeapEmpty to user",);
                    let _ = to_user.send(ToApp::HeapEmpty(s_id)).await;
                }
                ToAppMgr::FromDatastore(LibResponse::ChoppingDone(
                    s_id,
                    data_cst_id,
                    hash_cst_id,
                    mut c_no_hash_pairs,
                )) => {
                    let mut processed_pairs: Vec<(u8, u8, u64)> =
                        Vec::with_capacity(c_no_hash_pairs.len());
                    let mut chunk_no: u8 = 0;
                    while !c_no_hash_pairs.is_empty() {
                        let data = c_no_hash_pairs.remove(0);
                        let mut d_bytes = data.bytes();
                        while !d_bytes.is_empty() {
                            let c_no = d_bytes.remove(0);
                            let h0 = d_bytes.remove(0);
                            let h1 = d_bytes.remove(0);
                            let h2 = d_bytes.remove(0);
                            let h3 = d_bytes.remove(0);
                            let h4 = d_bytes.remove(0);
                            let h5 = d_bytes.remove(0);
                            let h6 = d_bytes.remove(0);
                            let h7 = d_bytes.remove(0);
                            let root_hash = u64::from_be_bytes([h0, h1, h2, h3, h4, h5, h6, h7]);
                            eprintln!("pushing: {} {}", c_no, root_hash);
                            processed_pairs.push((chunk_no, c_no, root_hash));
                        }
                        chunk_no += 1;
                    }
                    let _ = to_user
                        .send(ToApp::ChoppingDone(
                            s_id,
                            data_cst_id,
                            hash_cst_id,
                            processed_pairs,
                        ))
                        .await;
                    //TODO
                }
                ToAppMgr::FromDatastore(LibResponse::CustomNeighborRequest(
                    s_id,
                    g_id,
                    req_type,
                    c_data,
                )) => {
                    eprintln!("AppMgr sending CustNeighReq to user",);
                    let _ = to_user
                        .send(ToApp::CustomNeighborRequest(s_id, g_id, req_type, c_data))
                        .await;
                }
                ToAppMgr::FromDatastore(LibResponse::CustomNeighborResponse(
                    s_id,
                    g_id,
                    resp_type,
                    c_data,
                )) => {
                    eprintln!("AppMgr sending CustomNeighborResponse to user",);
                    let _ = to_user
                        .send(ToApp::CustomNeighborResponse(s_id, g_id, resp_type, c_data))
                        .await;
                }
                ToAppMgr::FromDatastore(LibResponse::PolicyNotMet(s_id, sm_type, data)) => {
                    //  send it back to App
                    let _ = to_user.send(ToApp::PolicyNotMet(s_id, sm_type, data)).await;
                }
                ToAppMgr::GetCIDsForTags(swarm_id, n_id, tags, all_first_pages) => {
                    eprintln!("We are requesting tags {:?} for {:?} swarm", tags, swarm_id);
                    let _ = to_user
                        .send(ToApp::GetCIDsForTags(swarm_id, n_id, tags, all_first_pages))
                        .await;
                }
                ToAppMgr::CIDsForTag(s_id, n_id, _tag, cid, data) => {
                    // eprintln!("We are supposed to send those back to select swarm and neighbor");

                    if let Some(to_app_data) = app_mgr.app_data_store.get(&s_id) {
                        let _ = to_app_data
                            .send(ToAppData::SendFirstPage(n_id, cid, data))
                            .await;
                    }
                }
                // ToAppMgr::ReadSuccess(s_id, c_id, dtype, data_vec) => {
                ToAppMgr::FromDatastore(LibResponse::ReadSuccess(
                    s_id,
                    s_name,
                    c_id,
                    dtype,
                    starting_page,
                    is_last,
                    data_vec,
                )) => {
                    for data in &data_vec {
                        if data.is_empty() {
                            eprintln!("ReadSuccess with empty data: {}", data.get_hash());
                        }
                    }
                    if app_mgr
                        .get_swarm_state(&s_name)
                        .is_some_and(|s| s.app_type.is_none())
                        && c_id == 0
                        && starting_page == 0
                        && !data_vec.is_empty()
                        && !data_vec[0].is_empty()
                    {
                        // if
                        // // s_state.app_type.is_none() &&
                        // chunk_no == 0 && !data_vec.is_empty() {
                        // if !data_vec[0].is_empty() {
                        let app_type = if data_vec[0].len() == 1 {
                            AppType::from(data_vec[0].first_byte())
                        } else {
                            let dlen = u16::from_be_bytes([
                                data_vec[0].second_byte(),
                                data_vec[0].third_byte(),
                            ]);
                            let app_byte = data_vec[0].ref_bytes()[3 + dlen as usize];
                            // eprintln!("AppType Byte[0]: {}", data_vec[0].first_byte());
                            // eprintln!("AppType Byte[1]: {}", data_vec[0].second_byte());
                            // eprintln!("AppType Byte[2]: {}", data_vec[0].third_byte());
                            // eprintln!("AppType Byte[3]: {}", data_vec[0].forth_byte());
                            AppType::from(app_byte)
                        };
                        // s_state.app_type = Some(app_type);
                        app_mgr
                            .update_app_data_founder(s_id, Some(app_type), s_name.clone())
                            .await;
                        eprintln!("{s_id} Updated AppType: {app_type:?}");
                        //     }
                        // }
                    }
                    if !is_last {
                        // if starting_page == 0 && !is_last {
                        // if let Some((cc_sid, cc_cid, _dt)) =
                        // app_mgr.update_pending_read(s_id, c_id, dtype)
                        app_mgr.add_read(s_id, c_id, dtype)
                        // {
                        //     if let Some(to_app_data) = app_mgr.app_data_store.get(&cc_sid) {
                        //         let _ = to_app_data.send(ToAppData::ReadCancel(cc_cid)).await;
                        //     }
                        // }
                    } else {
                        app_mgr.remove_read(s_id, c_id, dtype);
                    }
                    let _ = to_user
                        .send(ToApp::ReadSuccess(
                            s_id,
                            s_name,
                            c_id,
                            dtype,
                            starting_page,
                            data_vec,
                        ))
                        .await;
                    //     }
                    //     Requestor::Search => {
                    //         let _ = to_search_enigne
                    //             .send(SearchMsg::ReadSuccess(s_name, c_id, dtype, data_vec))
                    //             .await;
                    //     }
                    // }
                }
                ToAppMgr::FromDatastore(LibResponse::ReadError(s_id, c_id, error)) => {
                    // match requestor {
                    //     Requestor::App => {
                    let _ = to_user.send(ToApp::ReadError(s_id, c_id, error)).await;
                    //     }
                    //     Requestor::Search => {
                    //         let _ = to_search_enigne
                    //             .send(SearchMsg::ReadError(s_id, c_id, error))
                    //             .await;
                    //     }
                    // }
                }
                ToAppMgr::FromDatastore(LibResponse::DownloadingPages(s_id, c_id, dtype)) => {
                    // if chunk_no == 0 && !is_last {
                    // if let Some((cc_sid, cc_cid, _dt)) =
                    // app_mgr.update_pending_read(s_id, c_id, dtype)
                    app_mgr.add_read(s_id, c_id, dtype);
                    // {
                    //     if let Some(to_app_data) = app_mgr.app_data_store.get(&cc_sid) {
                    //         let _ = to_app_data.send(ToAppData::ReadCancel(cc_cid)).await;
                    //     }
                    // }
                    // }
                    let _ = to_user.send(ToApp::ReadInProgress(s_id, c_id)).await;
                }
                ToAppMgr::TransformLinkRequest(boxed_s_data) => {
                    let _ = app_mgr
                        .active_app_data
                        .1
                        .send(ToAppData::TransformLinkRequest(*boxed_s_data))
                        .await;
                }
                ToAppMgr::FromApp(LibRequest::SetActiveApp(swarm_name)) => {
                    eprintln!("SetActiveApp req");
                    if let Ok(s_id) = app_mgr.set_active(&swarm_name) {
                        let _ = to_user.send(ToApp::ActiveSwarm(swarm_name, s_id)).await;
                    } else {
                        let curr_id = app_mgr.active_app_data.0;
                        eprintln!("SetActiveApp {}", curr_id);
                        if let Some(curr_swarm) = app_mgr.get_name(curr_id) {
                            let _ = to_user.send(ToApp::ActiveSwarm(curr_swarm, curr_id)).await;
                            eprintln!("Trying to join {}…", swarm_name);
                            //TODO: we should try to join requested swarm
                            // by searching for it in neighboring_swarms
                            let _ = to_gnome_mgr
                                .send(ToGnomeManager::JoinSwarm(swarm_name, None))
                                .await;
                        } else {
                            eprintln!("Problem: could not get name for {}", curr_id);
                        }
                    }
                }
                ToAppMgr::FromApp(LibRequest::NewStoragePolicy(sp_v)) => {
                    config.storage_rules = sp_v;
                    app_mgr.apply_new_storage_rules(&config.storage_rules).await;
                }
                ToAppMgr::StartUnicast => {
                    let _ = app_mgr
                        .active_app_data
                        .1
                        .send(ToAppData::StartUnicast)
                        .await;
                }
                ToAppMgr::StartBroadcast => {
                    let _ = app_mgr
                        .active_app_data
                        .1
                        .send(ToAppData::StartBroadcast)
                        .await;
                }
                ToAppMgr::EndBroadcast(c_id) => {
                    eprintln!("ToAppMgr::EndBroadcast");
                    let _ = app_mgr
                        .active_app_data
                        .1
                        .send(ToAppData::EndBroadcast(c_id))
                        .await;
                }
                ToAppMgr::SubscribeBroadcast(s_id, c_id) => {
                    eprintln!("ToAppMgr::SubscribeBroadcast");
                    // let _ = app_mgr
                    //     .active_app_data
                    //     .1
                    if let Some(sender) = app_mgr.app_data_store.get(&s_id) {
                        let _ = sender.send(ToAppData::SubscribeBroadcast(c_id)).await;
                    }
                }
                ToAppMgr::UnsubscribeBroadcast(s_id, c_id) => {
                    eprintln!("ToAppMgr::UnsubscribeBroadcast");
                    if let Some(sender) = app_mgr.app_data_store.get(&s_id) {
                        let _ = sender.send(ToAppData::UnsubscribeBroadcast(c_id)).await;
                    }
                    // let _ = app_mgr
                    //     .active_app_data
                    //     .1
                    //     .send(ToAppData::UnsubscribeBroadcast)
                    //     .await;
                }
                ToAppMgr::StartMulticast => {
                    let _ = app_mgr
                        .active_app_data
                        .1
                        .send(ToAppData::StartMulticast)
                        .await;
                }
                ToAppMgr::EndMulticast(c_id) => {
                    eprintln!("ToAppMgr::EndMulticast");
                    let _ = app_mgr
                        .active_app_data
                        .1
                        .send(ToAppData::EndMulticast(c_id))
                        .await;
                }
                ToAppMgr::SubscribeMulticast(s_id, c_id) => {
                    eprintln!("ToAppMgr::SubscribeMulticast");
                    // let _ = app_mgr
                    //     .active_app_data
                    //     .1
                    if let Some(sender) = app_mgr.app_data_store.get(&s_id) {
                        let _ = sender.send(ToAppData::SubscribeMulticast(c_id)).await;
                    }
                }
                ToAppMgr::UnsubscribeMulticast(s_id, c_id) => {
                    eprintln!("ToAppMgr::UnsubscribeMulticast");
                    // let _ = app_mgr
                    //     .active_app_data
                    //     .1
                    if let Some(sender) = app_mgr.app_data_store.get(&s_id) {
                        let _ = sender.send(ToAppData::UnsubscribeMulticast(c_id)).await;
                    }
                }
                ToAppMgr::SendToBCastSource(s_id, bc_id, data) => {
                    if app_mgr.active_app_data.0 == s_id {
                        let res = app_mgr
                            .active_app_data
                            .1
                            .send(ToAppData::SendToBCastSource(bc_id, data))
                            .await;
                        if res.is_err() {
                            eprintln!("SendToBCastSource 1: {}", res.err().unwrap());
                        }
                    } else if let Some(sender) = app_mgr.app_data_store.get(&s_id) {
                        let res = sender.send(ToAppData::SendToBCastSource(bc_id, data)).await;
                        if res.is_err() {
                            eprintln!("SendToBCastSource 2: {}", res.err().unwrap());
                        }
                    } else {
                        eprintln!("Could not find {} swarm to pass Uplink Data", s_id);
                    }
                }
                ToAppMgr::SendToMCastSource(s_id, mc_id, data) => {
                    if app_mgr.active_app_data.0 == s_id {
                        let res = app_mgr
                            .active_app_data
                            .1
                            .send(ToAppData::SendToMCastSource(mc_id, data))
                            .await;
                        if res.is_err() {
                            eprintln!("SendToMCastSource 1: {}", res.err().unwrap());
                        }
                    } else if let Some(sender) = app_mgr.app_data_store.get(&s_id) {
                        let res = sender.send(ToAppData::SendToMCastSource(mc_id, data)).await;
                        if res.is_err() {
                            eprintln!("SendToMCastSource 2: {}", res.err().unwrap());
                        }
                    } else {
                        eprintln!("Could not find {} swarm to pass Uplink Data", s_id);
                    }
                }
                ToAppMgr::ListNeighbors => {
                    let _ = app_mgr
                        .active_app_data
                        .1
                        .send(ToAppData::ListNeighbors)
                        .await;
                }
                ToAppMgr::NeighborsListing(s_id, neighbors) => {
                    let _ = to_user.send(ToApp::Neighbors(s_id, neighbors)).await;
                }
                ToAppMgr::ChangeDiameter(s_id, new_diameter) => {
                    if s_id != app_mgr.active_app_data.0 {
                        eprintln!("Currently you can only ChangeDiameter to an active swarm");
                        continue;
                    }
                    // but for now we just test if this functionality works
                    let _ = app_mgr
                        .active_app_data
                        .1
                        .send(ToAppData::ChangeDiameter(new_diameter))
                        .await;
                }
                ToAppMgr::ChangeContent(s_id, c_id, d_type, data_vec) => {
                    if s_id != app_mgr.active_app_data.0 {
                        eprintln!("Currently you can only ChangeContent to an active swarm");
                        continue;
                    }
                    // eprintln!("app mgr received CC request, sending to app data");
                    // for data in &data_vec {
                    //     eprintln!("h:{}, d: {:?}", data.get_hash(), data);
                    // }
                    let _ = app_mgr
                        .active_app_data
                        .1
                        .send(ToAppData::ChangeContent(c_id, d_type, data_vec))
                        .await;
                }
                ToAppMgr::AppendContent(s_id, d_type, data) => {
                    //TODO: not sure if this is necessary
                    if s_id != app_mgr.active_app_data.0 {
                        eprintln!("Currently you can only AppendContent to an active swarm");
                        continue;
                    }
                    let _ = app_mgr
                        .active_app_data
                        .1
                        .send(ToAppData::AppendContent(d_type, data))
                        .await;
                }
                ToAppMgr::AppendMultipleContents(s_id, tch_pairs) => {
                    // if s_id != app_mgr.active_app_data.0 {
                    //     eprintln!("Currently you can only AppendContent to an active swarm");
                    //     continue;
                    // }
                    if let Some(sender) = app_mgr.app_data_store.get(&s_id) {
                        let _ = sender
                            .send(ToAppData::AppendMultipleContents(tch_pairs))
                            .await;
                    }
                }
                ToAppMgr::AppendData(s_id, c_id, data) => {
                    if let Some(sender) = app_mgr.app_data_store.get(&s_id) {
                        let _ = sender.send(ToAppData::AppendData(c_id, data)).await;
                    }
                }
                ToAppMgr::RemoveData(s_id, c_id, data_id) => {
                    if let Some(sender) = app_mgr.app_data_store.get(&s_id) {
                        let _ = sender.send(ToAppData::RemoveData(c_id, data_id)).await;
                    }
                }
                ToAppMgr::UpdateData(s_id, c_id, d_id, data) => {
                    if let Some(sender) = app_mgr.app_data_store.get(&s_id) {
                        let _ = sender.send(ToAppData::UpdateData(c_id, d_id, data)).await;
                    }
                }
                ToAppMgr::AppDefined(s_id, app_msg) => {
                    if let Some(sender) = app_mgr.app_data_store.get(&s_id) {
                        let _ = sender.send(ToAppData::AppDefined(app_msg)).await;
                    }
                }
                // ToAppMgr::AppendShelledDatas(_s_id, c_id, data) => {
                //     //TODO
                //     // let mut data_hashes = vec![];
                //     // let bytes = data.bytes();
                //     // for chunk in bytes.chunks_exact(8) {
                //     //     data_hashes.push(u64::from_be_bytes(chunk.try_into().unwrap()))
                //     // }
                //     let _ = app_mgr
                //         .active_app_data
                //         .send(ToAppData::AppendShelledDatas(c_id, hash_data, data))
                //         .await;
                // }
                ToAppMgr::ContentAdded(s_id, c_id, d_type, main_page) => {
                    // eprintln!("GENERATE ToApp::NewContent({:?},{:?})", c_id, d_type);
                    let _ = to_user
                        .send(ToApp::NewContent(s_id, c_id, d_type, main_page))
                        .await;
                }
                ToAppMgr::ContentLoadedFromDisk(s_id, c_id, d_type, main_page) => {
                    // eprintln!("GENERATE ToApp::NewContent({:?},{:?})", c_id, d_type);
                    if c_id > 0 {
                        let _ = to_user
                            .send(ToApp::NewContent(s_id, c_id, d_type, main_page))
                            .await;
                    } else {
                        // eprintln!("Not informing user about Manifest in {:?}", s_id);
                        if let Some(to_app_data) = app_mgr.app_data_store.get(&s_id) {
                            let _ = to_app_data
                                .send(ToAppData::ReadAllPages(Requestor::App, c_id))
                                .await;
                            // let _ = to_app_data.send(ToAppData::AppType).await;
                        }
                    }
                }
                ToAppMgr::ContentRequestedFromNeighbor(s_id, c_id, d_type) => {
                    if c_id > 0 {
                        let _ = to_user
                            .send(ToApp::NewContent(s_id, c_id, d_type, Data::empty(0)))
                            .await;
                    } else {
                        // eprintln!("Not informing user about Manifest in {:?}", s_id);
                        // if let Some(to_app_data) = app_mgr.app_data_store.get(&s_id) {
                        //     let _ = to_app_data.send(ToAppData::ReadData(c_id)).await;
                        // }
                    }
                }
                ToAppMgr::ContentChanged(s_id, c_id, d_type, mpo) => {
                    eprintln!("ToApp::ContentChanged({:?})", c_id,);
                    let _ = to_user
                        .send(ToApp::ContentChanged(s_id, c_id, d_type, mpo))
                        .await;
                }
                ToAppMgr::ProvideGnomeToSwarmMapping => {
                    eprintln!("User wants a mapping");
                    let _ = to_user
                        .send(ToApp::NameToIDMapping(app_mgr.get_mapping()))
                        .await;
                }
                ToAppMgr::FromDatastore(
                    // _requestor,
                    LibResponse::SwarmSyncedExt(_s_id, _s_name, _root_hash, _appdata_sender),
                ) => {
                    eprintln!("Unexpected SwarmSyncedExt message");
                }
                ToAppMgr::FromDatastore(LibResponse::AppType(s_id, s_name, app_type)) => {
                    eprintln!("update 1");
                    if app_type.is_none() {
                        eprintln!("TODO:We should discover AppType from Manifest");
                        if let Some(sender) = app_mgr.app_data_store.get(&s_id) {
                            //TODO
                            let _ = sender
                                .send(ToAppData::ReadPagesRange(Requestor::App, 0, 0, 0))
                                .await;
                        }
                    }
                    app_mgr
                        .update_app_data_founder(s_id, app_type, s_name)
                        .await;
                }
                ToAppMgr::FromDatastore(LibResponse::SwarmSynced(s_id)) => {
                    let was_own_swarm = app_mgr.swarm_synced(s_id).await;
                    if !own_swarm_started && was_own_swarm {
                        own_swarm_started = true;
                        own_swarm_activated = true;
                    }
                    if let Some(s_name) = app_mgr.get_name(s_id) {
                        app_mgr
                            .update_storage_policy_for(&s_name, &config.storage_rules, vec![])
                            .await;
                    }
                    // eprintln!("SwarmSynced {}", s_id);
                    // if !own_swarm_activated && own_swarm_started {
                    //     if let Some(s_name) = app_mgr.get_name(s_id) {
                    //         if s_name == my_name {
                    //             own_swarm_activated = true;
                    //             let _ = to_app_mgr
                    //                 .send(ToAppMgr::SetActiveApp(my_name.clone()))
                    //                 .await;
                    //             let _ = to_user
                    //                 .send(ToApp::ActiveSwarm(my_name.clone(), s_id))
                    //                 .await;
                    //         }
                    //     }
                    // }
                    // if let Some((expected_name, swarm_to_drop)) =
                    //     swarm_swap.leave_when_joined.take()
                    // {
                    //     if let Some(s_name) = app_mgr.get_name(s_id) {
                    //         if expected_name == s_name {
                    //             swarm_swap.is_leaving_a_swarm = Some(swarm_to_drop.clone());
                    //             let _ = to_gnome_mgr
                    //                 .send(ToGnomeManager::LeaveSwarm(swarm_to_drop.1))
                    //                 .await;
                    //             let _ = to_user
                    //                 .send(ToApp::Disconnected(
                    //                     false,
                    //                     swarm_to_drop.1,
                    //                     swarm_to_drop.0,
                    //                 ))
                    //                 .await;
                    //         } else {
                    //             swarm_swap.leave_when_joined = Some((expected_name, swarm_to_drop));
                    //         }
                    //     }
                    // }
                    // let can_be_dropped = app_mgr.set_synced(s_id);
                    // if app_mgr.number_of_connected_swarms() >= config.max_connected_swarms
                    //     && can_be_dropped
                    // {
                    //     if let Some(sw_name) = app_mgr.get_name(s_id) {
                    //         eprintln!("SwapNewSwarm 1");
                    //         let _ = to_app_mgr
                    //             .send(ToAppMgr::SwapNewSwarm(Some((sw_name, s_id))))
                    //             .await;
                    //         // eprintln!(
                    //         //     "TODO: we have to trigger swarm swap mechanism (and implement it)"
                    //         // );
                    //         continue;
                    //     }
                    // }
                    // eprintln!("!own_swarm_started");
                    // if let Some(founder) = app_mgr.get_swarm_founder(&s_id) {
                    //     if founder.is_any() {
                    //         eprintln!("Not starting my swarm - current founder is any");
                    //     } else {
                    //         if !own_swarm_started {
                    //             if founder != my_name.founder {
                    //                 eprintln!(
                    //                     "Starting a new swarm, where I {} am Founder…",
                    //                     my_name
                    //                 );
                    //                 let _ = to_gnome_mgr
                    //                     .send(ToGnomeManager::JoinSwarm(my_name.clone(), None))
                    //                     .await;
                    //             } else {
                    //                 let _ = to_app_mgr
                    //                     .send(ToAppMgr::SetActiveApp(my_name.clone()))
                    //                     .await;
                    //                 let _ = to_user
                    //                     .send(ToApp::ActiveSwarm(my_name.clone(), s_id))
                    //                     .await;
                    //                 own_swarm_activated = true;
                    //             }
                    //             own_swarm_started = true;
                    //         } else if !own_swarm_activated && founder == my_name.founder {
                    //             eprintln!("own_swarm_activated");
                    //             own_swarm_activated = true;
                    //             let _ = to_user
                    //                 .send(ToApp::ActiveSwarm(my_name.clone(), s_id))
                    //                 .await;
                    //         }
                    //     }
                    // }
                }
                // ToAppMgr::FromSearch(LibRequest::ReadData(s_id, c_id)) => {
                //     //TODO: send request to datastore
                //     if let Some(to_app_data) = app_mgr.app_data_store.get(&s_id) {
                //         let _ = to_app_data
                //             .send(ToAppData::ReadData(Requestor::Search, c_id))
                //             .await;
                //     }
                // }
                ToAppMgr::TimeoutOver(t_type) => {
                    if quit_application {
                        eprintln!("Ignoring {t_type:?}, app terminating.");
                        break;
                    }
                    match t_type {
                        TimeoutType::AddToWaitList(s_name) => {
                            app_mgr.add_swarm_to_wait_list(s_name);
                        }
                        TimeoutType::AuditReads => {
                            for (s_id, c_ids) in app_mgr.read_list() {
                                if let Some(sender) = app_mgr.app_data_store.get(&s_id) {
                                    let _ = sender.send(ToAppData::ReadRefresh(c_ids)).await;
                                } else {
                                    // TODO: and if it doesn't exist we drop
                                    // that pair from read list
                                }
                            }
                        }
                        TimeoutType::AuditMemoryForSwarm(s_id, s_name) => {
                            // check if s_id & s_name match,
                            // if so send request to_app_data_send
                            // if not: ignore, since that swarm instance is gone
                            if let Some(sender) = app_mgr.app_data_store.get(&s_id) {
                                let res = sender.send(ToAppData::RunMemoryUseAudit(1)).await;
                                if res.is_err() {
                                    let err = res.err().unwrap();
                                    eprintln!(
                                        "{s_id} RunMemoryUseAudit sending failed:\n{:?}\n",
                                        err.to_string(),
                                    );
                                }
                            } else {
                                eprintln!("Can not audit memory for {} {}", s_id, s_name);
                            }
                        }
                        TimeoutType::IsSwarmSynced(s_id, s_name) => {
                            eprintln!("IsSwarmSynced({},{})", s_id, s_name);
                            if let Some(s_state) = app_mgr.get_swarm_state(&s_name) {
                                if s_state.s_id == s_id {
                                    if s_state.is_synced {
                                        eprintln!("{} Yes it is", s_id);
                                        executor
                                            .spawn(start_a_timer(
                                                to_app_mgr.clone(),
                                                TimeoutType::AuditMemoryForSwarm(
                                                    s_id,
                                                    s_name.clone(),
                                                ),
                                                Duration::from_secs(60),
                                            ))
                                            .detach();
                                    } else {
                                        eprintln!("{} No it is not.", s_id);
                                        if let Some(to_app_data) = app_mgr.app_data_store.get(&s_id)
                                        {
                                            // if quit_application {
                                            //     let _ = to_app_data.send(ToAppData::Terminate);
                                            // } else {
                                            let _ =
                                                to_app_data.send(ToAppData::TimeoutSyncCheck).await;
                                            // }
                                        }
                                        executor
                                            .spawn(start_a_timer(
                                                to_app_mgr.clone(),
                                                TimeoutType::IsSwarmSynced(s_id, s_name.clone()),
                                                Duration::from_secs(5),
                                            ))
                                            .detach();
                                    }
                                }
                            } else {
                                // TODO: if it was generic swarm name,
                                // then find it's new name and check
                                if s_name.founder.is_any() {
                                    if let Some(new_name) = app_mgr.get_name(s_id) {
                                        eprintln!("was generic…");
                                        executor
                                            .spawn(start_a_timer(
                                                to_app_mgr.clone(),
                                                TimeoutType::IsSwarmSynced(s_id, new_name.clone()),
                                                Duration::from_secs(1),
                                            ))
                                            .detach();
                                    }
                                }
                                eprintln!("{} Swarm {} is no more…", s_id, s_name);
                            }
                        }
                        TimeoutType::Cooldown => {
                            app_mgr.cooldown_over();
                            // TODO: use timeout to Join/Leave a new swarm
                            //
                            // swarm_swap.set_cooldown(false);
                            // if app_mgr.number_of_connected_swarms() >= config.max_connected_swarms {
                            //     let _ = to_app_mgr
                            //         .send(ToAppMgr::QueryForNeighboringSwarms(None))
                            //         .await;
                            // }
                        }
                        TimeoutType::NewSwarmsAvailable => {
                            if has_neighbors {
                                if let Some((s_id, new_swarms_avail)) =
                                    swarm_swap.pending_new_swarms.take()
                                {
                                    if app_mgr.has_swarm_id(s_id) {
                                        let _ = to_app_mgr
                                            .send(ToAppMgr::FromGMgr(
                                                FromGnomeManager::NewSwarmsAvailable(
                                                    s_id,
                                                    new_swarms_avail,
                                                ),
                                            ))
                                            .await;
                                    } else if let Some(query_id) = swarm_swap.next_query_item() {
                                        // If this list is empty, we query next Swarm.
                                        let _ = to_gnome_mgr
                                            .send(ToGnomeManager::ProvideNeighboringSwarms(
                                                query_id,
                                            ))
                                            .await;
                                    } else {
                                        if !swarm_swap.is_cooldown() {
                                            eprintln!("Cooldown start 1");
                                            executor
                                                .spawn(start_a_timer(
                                                    to_app_mgr.clone(),
                                                    TimeoutType::Cooldown,
                                                    Duration::from_secs(5),
                                                ))
                                                .detach();
                                            swarm_swap.set_cooldown(true);
                                        }
                                    }
                                }
                            }
                        }
                        TimeoutType::PeriodicalCheckForNewSwarms => {
                            if has_neighbors {
                                executor
                                    .spawn(start_a_timer(
                                        to_app_mgr.clone(),
                                        TimeoutType::PeriodicalCheckForNewSwarms,
                                        Duration::from_secs(15),
                                    ))
                                    .detach();
                                app_mgr.update_swap_state_after_leave(None, true).await;
                            }
                            // if !swarm_swap.is_cooldown() {
                            //     eprintln!("Periodical Cooldown start");
                            //     spawn(start_a_timer(
                            //         to_app_mgr.clone(),
                            //         TimeoutType::Cooldown,
                            //         Duration::from_secs(5),
                            //     ));
                            //     swarm_swap.set_cooldown(true);
                            // }
                        }
                        TimeoutType::HasNeighbors => {
                            has_neighbors = true;
                        }
                    }
                }
                ToAppMgr::FromGMgr(message) => {
                    //TODO: serve this
                    // while let Ok(message) = from_gnome_mgr.recv().await {
                    match message {
                        FromGnomeManager::AllNeighborsGone => {
                            //TODO: start a timer, if application does not provide NetworkSettings
                            // before timeout, request starting a listening swarm
                            eprintln!("AppMgr: AllNeighborsGone");
                            has_neighbors = false;
                            app_mgr.reset_swap_state();
                            let _ = to_user.send(ToApp::AllNeighborsGone).await;

                            //TODO: stop sending JoinRandom requests
                            // TODO: only send JoinSwarm with Some NetworkSettings
                            // TODO: find and send to GMgr some NetworkSettings
                        }
                        FromGnomeManager::MyName(m_name) => {
                            eprintln!("I know my id: {}", m_name);
                            app_mgr.update_my_name(m_name.clone());
                            my_name = m_name
                        }
                        FromGnomeManager::SwarmFounderDetermined(swarm_id, s_name) => {
                            executor
                                .spawn(start_a_timer(
                                    to_app_mgr.clone(),
                                    TimeoutType::HasNeighbors,
                                    Duration::from_millis(3000),
                                    // Duration::from_millis(5),
                                ))
                                .detach();
                            // eprintln!("SwarmFounderDet {}: {}", swarm_id, s_name.founder);
                            // if s_name.founder != my_name.founder {
                            //     eprintln!("Starting timer");
                            //     spawn(start_a_timer(
                            //         to_app_mgr.clone(),
                            //         TimeoutType::StartOwnSwarm,
                            //         Duration::from_millis(1000),
                            //         // Duration::from_millis(5),
                            //     ));
                            // }
                            //
                            // let sender = app_mgr.app_data_store.get(&swarm_id).unwrap();
                            // let _ = sender.send(ToAppData::AppType).await;
                            //
                            // We set a default AppType, and when response
                            // comes, we update it.
                            app_mgr
                                .update_app_data_founder(swarm_id, Some(AppType::Catalog), s_name)
                                .await;

                            // This is in order to trigger initial home swarm activation
                            app_mgr.active_app_data =
                                (SwarmID(255), app_mgr.active_app_data.1.clone());
                            executor
                                .spawn(start_a_timer(
                                    to_app_mgr.clone(),
                                    TimeoutType::PeriodicalCheckForNewSwarms,
                                    Duration::from_secs(60),
                                ))
                                .detach();
                        }
                        FromGnomeManager::MyPublicIPs(ip_list) => {
                            // eprintln!("dapp_lib got list of my public IP");
                            // for (ip, port, nat, (rule, val)) in &ip_list {
                            //     eprintln!(
                            //         "dapp_lib Pub IP: {}:{} ({:?}, {:?}:{})",
                            //         ip, port, nat, rule, val
                            //     );
                            // }
                            let _ = to_user.send(ToApp::MyPublicIPs(ip_list)).await;
                        }
                        FromGnomeManager::NewSwarmsAvailable(s_id, neighboring_swarms) => {
                            eprintln!(
                                "FromGnomeManager::NewSwarmsAvailable({},{:?})",
                                s_id, neighboring_swarms
                            );
                            app_mgr.update_swap_state_after_leave(None, false).await;
                            // if neighboring_swarms.is_empty() {
                            //     continue;
                            // }
                            // if swarm_swap.is_leaving_a_swarm.is_some() {
                            //     eprintln!(
                            //         "NewSwarmsAvailable, but we are in process of leaving a swarm"
                            //     );
                            //     //TODO: maybe a delayed send?
                            //     // let prev_pending = swarm_swap.pending_new_swarms.take();
                            //     // if prev_pending.is_none() {
                            //     if swarm_swap.pending_new_swarms.is_none() {
                            //         eprintln!("Starting a timer for NewSwarms");
                            //         swarm_swap.pending_new_swarms =
                            //             Some((s_id, neighboring_swarms));
                            //         spawn(start_a_timer(
                            //             to_app_mgr.clone(),
                            //             TimeoutType::NewSwarmsAvailable,
                            //             Duration::from_secs(5),
                            //         ));
                            //     }
                            //     // let _ =to_app_mgr
                            //     // .send(ToAppMgr::FromGMgr(FromGnomeManager::NewSwarmsAvailable(
                            //     //     s_id,
                            //     //     neighboring_swarms,
                            //     // )))
                            //     //     .await;
                            //     continue;
                            // }
                            // eprintln!(
                            //     "NewSwarmsAvailable from {} len: {}",
                            //     s_id,
                            //     neighboring_swarms.len()
                            // );
                            // for (sn, g_id, exists) in &neighboring_swarms {
                            //     eprintln!("{} (thru {} exists: {})", sn, g_id, exists);
                            // }
                            // // FromGnomeManager::NeighboringSwarms(s_id, neighboring_swarms) => {
                            // //TODO: here we need to filter received list, excluding those
                            // // we are already member of.
                            // let mapping = app_mgr.get_mapping();
                            // let mut filtered_swarms = Vec::with_capacity(neighboring_swarms.len());
                            // for (s_name, g_id, swarm_exists) in neighboring_swarms.into_iter() {
                            //     if mapping.contains_key(&s_name) {
                            //         eprintln!("Extending {}", s_name);
                            //         let _res = to_gnome_mgr
                            //             .send(ToGnomeManager::ExtendSwarm(s_name, s_id, g_id))
                            //             .await;
                            //         continue;
                            //     }
                            //     if !swarm_exists {
                            //         filtered_swarms.push((s_id, s_name, g_id));
                            //     }
                            // }
                            // // Then we update SwarmSwap structure to include this list.
                            // if !filtered_swarms.is_empty() {
                            //     swarm_swap.add_candidates(filtered_swarms);
                            //     // TODO: If list is not empty, we can proceed
                            //     // to Stage one of Swarm Swap.
                            //     eprintln!("SwapNewSwarm 2");
                            //     let _ = to_app_mgr.send(ToAppMgr::SwapNewSwarm(None)).await;
                            // } else {
                            //     if let Some(query_id) = swarm_swap.next_query_item() {
                            //         // If this list is empty, we query next Swarm.
                            //         let _ = to_gnome_mgr
                            //             .send(ToGnomeManager::ProvideNeighboringSwarms(query_id))
                            //             .await;
                            //     } else {
                            //         // If we have queried all possible Swarms, we start cooldown.
                            //         // TODO: spawn a timer
                            //         if !swarm_swap.is_cooldown() {
                            //             eprintln!("Cooldown start 1");
                            //             spawn(start_a_timer(
                            //                 to_app_mgr.clone(),
                            //                 TimeoutType::Cooldown,
                            //                 Duration::from_secs(5),
                            //             ));
                            //             swarm_swap.set_cooldown(true);
                            //         }
                            //     }
                            // }
                            // // eprintln!("TODO: {} neighboring swarms", s_id,);
                        }
                        FromGnomeManager::SwarmNeighbors(s_id, g_set) => {
                            //TODO
                            let mut neighbors = Vec::with_capacity(g_set.len());
                            for n_id in g_set {
                                neighbors.push(n_id);
                            }
                            let _ = to_user.send(ToApp::Neighbors(s_id, neighbors)).await;
                        }
                        FromGnomeManager::SwarmNeighborLeft(s_id, n_id) => {
                            //TODO
                            if app_mgr.active_app_data.0 == s_id {
                                let _ = to_user.send(ToApp::NeighborLeft(s_id, n_id)).await;
                            }
                        }
                        // FromGnomeManager::NewSwarmsAvailable(
                        //     swarm_id,
                        //     swarms_set, // (swarm_id, gnome_id, swarm_exists),
                        // ) => {
                        //     // TODO: make this part of swarm shifting logic
                        //     //
                        //     // We have to go through dapp-lib and can not directly join/extend
                        //     // from gnome manager since dapp-lib can decide it has no
                        //     // resources for starting a new swarm.
                        //     // Right now there is no such logic, but when time comes...
                        //     for (swarm_name, gnome_id, swarm_exists) in swarms_set {
                        //         if !own_swarm_started && swarm_name == my_name {
                        //             eprintln!(
                        //             "Oh, seems like my swarm is already there, I'll just join it"
                        //         );
                        //             own_swarm_started = true;
                        //         }
                        //         if swarm_exists {
                        //             eprintln!("Extending {}", swarm_name);
                        //             let _res = to_gnome_mgr
                        //                 .send(ToGnomeManager::ExtendSwarm(
                        //                     swarm_name, swarm_id, gnome_id,
                        //                 ))
                        //                 .await;
                        //         } else {
                        //             if app_mgr.number_of_connected_swarms()
                        //                 < config.max_connected_swarms
                        //             {
                        //                 eprintln!("NewSwarm available, joining: {}", swarm_name);
                        //                 let _res = to_gnome_mgr
                        //                     .send(ToGnomeManager::JoinSwarm(
                        //                         swarm_name,
                        //                         Some(gnome_id),
                        //                     ))
                        //                     .await;
                        //             } else {
                        //                 eprintln!("NewSwarm {} available, but we have no more swarm slots free", swarm_name);
                        //             }
                        //         }
                        //         // What we need to implement in order for following to
                        //         // work:
                        //         // - a timer mechanism for inquiry_cooldown
                        //         // - some structure that holds all necessary parameters
                        //         // for this mechanism to work properly
                        //         // - and also there is a legocy list of neighboring Swarms
                        //         // that we want to get rid of.
                        //         // - WORKING(not DONE) a message from Gnome (or from GnomeManager)
                        //         // indicating if Swarm under his care
                        //         // is safe to be disconnected or if there are some
                        //         // important message exchanges going on that prevent
                        //         // this from happening
                        //         // (for now we assume gnome is not busy)
                        //         // - DONE a similar message from upper Application layer
                        //         //   (for now we use SwarmSynced)
                        //         // - DONE hold information about swarms readiness to get
                        //         // swapped
                        //         // - DONE a messege to Gnome asking for his neighboring swarms
                        //         //
                        //         // TODO: implement Swarm rotation mechanism
                        //         // We have at hand a number of existing Swarms.
                        //         // They can give us access to some new Swarms through
                        //         // their Neighbors.
                        //         // Once in a while we can ask existing Swarm for it's
                        //         // neigboring Swarms.
                        //         // We compare that list with our current Swarms, and
                        //         // we get a list of new Swarms instantly available.
                        //         // Now for each of those new swarms we need to have
                        //         // a Swarm slot available so that we are never connected
                        //         // to more than config.max_connected_swarms.
                        //         // If there are no slots available, first
                        //         // we have to drop some existing Swarms.
                        //         // But we can not drop a Source Swarm (we can drop our own
                        //         // Swarm, but maybe we don't want to).
                        //         // We also can not drop Active Swarm (the one User is
                        //         // interacting with).
                        //         // So we create an UntouchableSwarm list with SwarmIDs
                        //         // we want to keep running.
                        //         //
                        //         // Every running Swarm should keep a State indicating
                        //         // whether or not underlying Gnome says it is safe to
                        //         // disconnect and also upper Application layer has to
                        //         // give consent.
                        //         // So either Gnome or Application send us a Message
                        //         // indicating a SwarmID that is safe to let go.
                        //         // Once we receive such a message, we update it's state,
                        //         // and check if all conditions to drop a Swarm are met.
                        //         // This conditions are:
                        //         // - a non-empty list of awaiting swarms
                        //         // - both Gnome and App give green light
                        //         // - this SwarmID is not on Untouchable list
                        //         //
                        //         // If all conditions are met we drop this Swarm and join
                        //         // the next one from the list of available Swarms.
                        //         // We repeat above until some condition is not met.
                        //         //
                        //         // If we have an empty list, we check if inquiry_cooldown
                        //         // flag is set. If it is true we are done.
                        //         // Otherwise we send an inquiry to next
                        //         // Gnome about it's neighboring Swarms.
                        //         // Once we receive a reply we filter that list and see if
                        //         // he has a new Swarm available. If he does we scan
                        //         // existing SwarmID to find one that has two green lights
                        //         // from both Gnome and Application and is not Untouchable.
                        //         // We drop existing and join a new.
                        //         // We repeat above until some condition is not met.
                        //         //
                        //         // If the reply from Gnome had no new Swarms, we query
                        //         // next one, until we have queried every existing Swarm.
                        //         // Once every existing Gnome was queried we spawn a Timer
                        //         // for inquiry_cooldown,
                        //         // so that we do not overwhelm the CPU.
                        //         // We also set a flag to indicate a timer is running,
                        //         // so that when we receive a green light message and
                        //         // there is no new swarms available and flag is set,
                        //         // we do nothing.
                        //         // Once the time is up we reset inquiry_cooldown flag,
                        //         // check if there are any
                        //         // Swarms with double green lights and if so we
                        //         // start querying round. If there are no Swarms with
                        //         // double green lights we do nothing.
                        //         //
                        //         // We also have to cover for case when user wants to
                        //         // follow a link and targeted Swarm is not connected.
                        //         // But in order for this to work we need to know if
                        //         // there is a Gnome that has targeted Swarm as his
                        //         // neighboring Swarm.
                        //         // If yes we search for doubly greenlighted Swarm,
                        //         // if none found then for single greenlighted from App,
                        //         // if none then single greenlighted from Gnome, if none
                        //         // then any and tell it to disconnect. Then we can connect
                        //         // to targeted Swarm.
                        //         // If we have no gnome that has targeted Swarm as his
                        //         // neighboring Swarm we have to notify user about it.
                        //         // Maybe in future we could provide User with
                        //         // unsynced Content from local storage, but that is
                        //         // not yet implemented.
                        //         //
                        //         //
                        //     }
                        //     // eprintln!("Join sent: {:?}", _res);
                        // }
                        FromGnomeManager::SwarmBusy(s_id, is_busy) => {
                            app_mgr.swarm_busy(s_id, is_busy).await;
                            // let can_be_dropped = app_mgr.set_busy(s_id, is_busy);
                            // if can_be_dropped {
                            //     if let Some(sw_name) = app_mgr.get_name(s_id) {
                            //         eprintln!("SwapNewSwarm 3");
                            //         let _ = to_app_mgr
                            //             .send(ToAppMgr::SwapNewSwarm(Some((sw_name, s_id))))
                            //             .await;
                            //     }
                            // eprintln!("TODO: we have to trigger swarm swap mechanism");
                            // }
                            // eprintln!("TODO: Swarm {} busy: {}", s_id, is_busy);
                        }

                        FromGnomeManager::SwarmJoined(s_id, s_name, to_swarm, from_swarm) => {
                            // TODO: in swarm-consensus we need to add a timeout when waiting
                            // for neighboring Gnomes so that we are not stuck forever there
                            // TODO: Check SwarmSwap if there are other NewSwarms waiting to join
                            app_mgr.swarm_joined(s_id, s_name.clone());
                            // TODO: make sure we are not running multiple timers
                            // for the same swarm
                            // TODO: first we have to make sure that given swarm is synced, and only after that should we run audit
                            executor
                                .spawn(start_a_timer(
                                    to_app_mgr.clone(),
                                    TimeoutType::IsSwarmSynced(s_id, s_name.clone()),
                                    Duration::from_secs(5),
                                ))
                                .detach();
                            swarm_swap.not_a_candidate(&s_name);
                            // if swarm_swap.has_candidates() {
                            //     eprintln!("SwapNewSwarm 4");
                            //     let _ = to_app_mgr.send(ToAppMgr::SwapNewSwarm(None)).await;
                            // }
                            eprintln!("{} joined {}", s_id, s_name);
                            // TODO: we need to identify to which application
                            //       given swarm should be assigned
                            // TODO: we need a bi-directional communication between
                            // AppMgr and each AppData
                            // TODO: we need a bi-directional comm between AppMgr and user App
                            let (to_app_data_send, to_app_data_recv) = achannel::unbounded();
                            // TODO: build an algorithm that decides how many pages should be provisioned
                            let max_pages_in_memory = 32768;
                            // eprintln!("spawning new serve_app_data");
                            let app_type =
                                if let Some((a_type, sr_name)) = swarm_start_requested.take() {
                                    if sr_name == s_name {
                                        eprintln!("Started a swarm: {a_type:?} {sr_name}");
                                        Some(a_type)
                                    } else {
                                        eprintln!("TODO: Started a Catalog swarm: {s_name}");
                                        eprintln!("was expecting: {a_type:?} {sr_name}");
                                        swarm_start_requested = Some((a_type, sr_name));
                                        None
                                    }
                                } else if !own_swarm_started {
                                    eprintln!("Assuming it was our own Catalog self-start");
                                    Some(AppType::Catalog)
                                } else {
                                    eprintln!("Was not waiting for SwarmStart");
                                    None
                                };
                            app_mgr.add_app_data(
                                s_name.clone(),
                                s_id,
                                app_type,
                                to_app_data_send.clone(),
                            );

                            let is_any_content_marked_by_search_engine = false;
                            // TODO: we should run following fn after we discover SwarmName
                            let storage_rule = determine_storage_policy(
                                my_name.founder,
                                app_type,
                                &s_name,
                                is_any_content_marked_by_search_engine,
                                &config.storage_rules,
                            );

                            let app_data = ApplicationData::new(
                                app_type,
                                config.storage.join(s_name.to_path()),
                                config.autosave,
                                (storage_rule, vec![]),
                                false, // heap auto forward
                            );
                            let c_ex = executor.clone();
                            let c_io = _io_executor.clone();
                            executor
                                .spawn(serve_app_data(
                                    c_ex,
                                    c_io,
                                    config.storage.clone(),
                                    max_pages_in_memory,
                                    s_id,
                                    app_data,
                                    to_app_data_send.clone(),
                                    to_app_data_recv,
                                    to_swarm,
                                    to_app_mgr.clone(),
                                    to_search_enigne.clone(),
                                    to_user.clone(),
                                ))
                                .detach();
                            let c_ex = executor.clone();
                            // let c_io = _io_executor.clone();
                            executor
                                .spawn(serve_swarm(
                                    c_ex,
                                    // c_io,
                                    Duration::from_millis(64),
                                    from_swarm,
                                    to_app_data_send.clone(),
                                ))
                                .detach();
                        }

                        // FromGnomeManager::SwarmTerminated(swarm_id, s_name) => {
                        //     eprintln!("dapp-lib got info about {} {} terminated", swarm_id, s_name);
                        //     to_app_mgr.send(ToAppMgr::SwarmTerminated(swarm_id, s_name));
                        // }
                        FromGnomeManager::RunningPolicies(policies) => {
                            let _ = to_user.send(ToApp::RunningPolicies(policies)).await;
                        }
                        FromGnomeManager::RunningCapabilities(caps) => {
                            let _ = to_user.send(ToApp::RunningCapabilities(caps)).await;
                        }
                        FromGnomeManager::RunningByteSets(bsets) => {
                            let _ = to_user.send(ToApp::RunningByteSets(bsets)).await;
                        }
                        FromGnomeManager::Disconnected(s_ids) => {
                            eprintln!("AppMgr received Disconnected:");
                            for (s_id, s_name) in &s_ids {
                                eprintln!("{} {}", s_id, s_name);
                            }
                            eprintln!();
                            if quit_application {
                                let _ = to_user.send(ToApp::Quit).await;
                                break 'outer;
                            } else {
                                // let active_id = app_mgr.active_app_data.0;
                                // let mut expected_id = swarm_swap.is_leaving_a_swarm.take();
                                for (s_id, s_name) in s_ids {
                                    app_mgr
                                        .swarm_disconnected(s_id, s_name, has_neighbors)
                                        .await;
                                    //TODO: replace following logic inside swarm_disconnected
                                    // expected_id = if let Some((exp_name, exp_id)) = expected_id {
                                    //     if exp_id == *s_id {
                                    //         None
                                    //     } else {
                                    //         Some((exp_name, exp_id))
                                    //     }
                                    // } else {
                                    //     None
                                    // };
                                    // app_mgr.remove_name_mapping(&s_name);
                                    // if let Some(app_data) = app_mgr.app_data_store.get(&s_id) {
                                    //     let _ = app_data.send(ToAppData::Terminate).await;
                                    // }
                                    // if swarm_swap.was_disconnect_planned(&(s_name.clone(), *s_id)) {
                                    //     eprintln!(
                                    //         "{} {} terminated (my id: {})",
                                    //         s_id, s_name, app_mgr.my_name.founder
                                    //     );
                                    //     // let _ = to_user
                                    //     //     .send(ToApp::Disconnected(false, *s_id, s_name.clone()))
                                    //     //     .await;
                                    //     continue;
                                    // }
                                    //     eprintln!("Not planned disconnection");
                                    //     if active_id == *s_id
                                    //         || s_name.founder == app_mgr.my_name.founder
                                    //     {
                                    //         eprintln!("Reconnecting with swarm {}", s_name);
                                    //         let _ = to_gnome_mgr
                                    //             .send(ToGnomeManager::JoinSwarm(s_name.clone(), None))
                                    //             .await;
                                    //         // we need to inform user about loosing active swarm
                                    //         // temporary we send Disconnected
                                    //         let _ = to_user
                                    //             .send(ToApp::Disconnected(true, *s_id, s_name.clone()))
                                    //             .await;
                                    //         // } else {
                                    //         //     eprintln!("Reconnecting with swarm {}", s_name);
                                    //         //     let _ = to_gnome_mgr
                                    //         //         .send(ToGnomeManager::JoinSwarm(s_name.clone(), None))
                                    //         //         .await;
                                    //         //     let _ = to_user
                                    //         //         .send(ToApp::Disconnected(true, *s_id, s_name.clone()))
                                    //         //         .await;
                                    //     }
                                    // }
                                    // if app_mgr.number_of_connected_swarms()
                                    //     > config.max_connected_swarms
                                    // {
                                    //     eprintln!("We have to drop more swarms");
                                    //     if swarm_swap.is_leaving_a_swarm.is_none() {
                                    //         if let Some(leave_pair) = swarm_swap
                                    //             .scheduled_to_disconnect
                                    //             .iter()
                                    //             .next()
                                    //             .cloned()
                                    //         {
                                    //             swarm_swap.scheduled_to_disconnect.remove(&leave_pair);
                                    //             swarm_swap.is_leaving_a_swarm =
                                    //                 Some(leave_pair.clone());
                                    //             let _ = to_gnome_mgr
                                    //                 .send(ToGnomeManager::LeaveSwarm(leave_pair.1))
                                    //                 .await;
                                    //             let _ = to_user
                                    //                 .send(ToApp::Disconnected(
                                    //                     false,
                                    //                     leave_pair.1,
                                    //                     leave_pair.0,
                                    //                 ))
                                    //                 .await;
                                    //         }
                                    //     } else {
                                    //         eprintln!("But there are no candidates to drop");
                                    //     }
                                }
                            }
                        }
                        FromGnomeManager::SelectedSwarm(s_name_opt) => {
                            eprintln!("SelectedSwarm recvd: {:?}", s_name_opt);
                            app_mgr.selected_swarm(s_name_opt);
                        }
                    }
                    // }                    //
                }
                ToAppMgr::SwapNewSwarm(swap_id_opt) => {
                    eprintln!("I am supposed to swap in a new swarm");
                    if swarm_swap.is_leaving_a_swarm.is_some()
                        || swarm_swap.leave_when_joined.is_some()
                    {
                        eprintln!("Another swapping procedure running");
                        continue;
                    }
                    if app_mgr.number_of_connected_swarms() > config.max_connected_swarms {
                        eprintln!("We have to drop some swarm");
                        if let Some((s_name, s_id)) = swap_id_opt {
                            eprintln!("Leaving {}", s_name);
                            swarm_swap.schedule_to_disconnect((s_name.clone(), s_id));
                            swarm_swap.is_leaving_a_swarm = Some((s_name.clone(), s_id));
                            let _ = to_gnome_mgr.send(ToGnomeManager::LeaveSwarm(s_id)).await;
                            let _ = to_user.send(ToApp::Disconnected(false, s_id, s_name)).await;
                        } else {
                            eprintln!("First we have to find a swarm to drop");
                            if let Some((s_name, s_id)) = app_mgr.ready_to_be_swapped() {
                                swarm_swap.is_leaving_a_swarm = Some((s_name.clone(), s_id));
                                let _ = to_gnome_mgr.send(ToGnomeManager::LeaveSwarm(s_id)).await;
                                let _ =
                                    to_user.send(ToApp::Disconnected(false, s_id, s_name)).await;
                            }
                        }
                        if !swarm_swap.is_cooldown() {
                            eprintln!("Cooldown start 0");
                            executor
                                .spawn(start_a_timer(
                                    to_app_mgr.clone(),
                                    TimeoutType::Cooldown,
                                    Duration::from_secs(5),
                                ))
                                .detach();
                            swarm_swap.set_cooldown(true);
                        }
                        continue;
                    }

                    //TODO: first stage of Swarm swap mechanism
                    // We have an existing Swarm ready to get swapped for a new
                    // one.
                    // First we need to make sure we have some new SwarmNames
                    // to choose from.
                    // if swarm_swap.has_candidates() {
                    if let Some((_s_thru_id, s_candidate_name, _g_thru_id)) =
                        swarm_swap.next_candidate()
                    {
                        eprintln!("There are some candidates to swap in: {}", s_candidate_name);
                        // If we have a new SwarmName we proceed.
                        // we do not have to LeaveSwarm if we have SwarmSlots available
                        if app_mgr.number_of_connected_swarms() >= config.max_connected_swarms {
                            eprintln!(
                                "We've reached max swarms limit: {}",
                                config.max_connected_swarms
                            );
                            if !own_swarm_activated {
                                eprintln!("Not leaving any swarm until our own swarm is running");
                                continue;
                            }
                            // TODO: entire swarm swap mechanism is very experimental
                            // and needs to be done in a more thoughtful way.
                            //
                            // TODO: We should keep our root swarm running.
                            // We have to also keep active swarm running.
                            // If we have max_connected_swarms = 2 then we can
                            // not swap when active != our root swarm.
                            // Maybe in this case swap_id_opt could contain active_swarm_id?
                            // But currently we allow our root swarm to get dropped.
                            // Then when we press AltCtrlH we go to empty village.
                            //
                            // TODO: Other thing is that we can jump to a swarm that was
                            // marked for removal - once it is marked it should not
                            // be listed as active and available to jump into.
                            // But if we activate a link leading to that marked swarm,
                            // what should happen then?
                            //
                            // TODO: And another bug I've noticed is when we are in between
                            // of swapping two swarms and we happen to jump to another
                            // swarm then we are being left with this single swarm being
                            // connected. There should be some mechanism that tries
                            // to join additional swarms.
                            let swap_opt = if let Some((sw_name, swap_id)) = swap_id_opt {
                                if swap_id.0 != app_mgr.active_app_data.0 .0 {
                                    Some((sw_name, swap_id))
                                } else {
                                    None
                                }
                            } else {
                                None
                            };
                            if let Some(swap_pair) = swap_opt {
                                eprintln!("About to leave swarm: {}", swap_pair.0);
                                swarm_swap.schedule_to_disconnect(swap_pair.clone());
                                // if swap_id.0 == s_thru_id.0 {
                                // eprintln!("TODO: We should not leave this swarm yet!");
                                swarm_swap.leave_when_joined =
                                    Some((s_candidate_name.clone(), swap_pair));
                                // } else {
                                //     let _ = to_gnome_mgr
                                //         .send(ToGnomeManager::LeaveSwarm(swap_id))
                                //         .await;
                                // }
                            } else if let Some(next_id) = app_mgr.ready_to_be_swapped() {
                                eprintln!(
                                    "About to leave swarm: {} (2) {}",
                                    next_id.0, app_mgr.active_app_data.0
                                );
                                swarm_swap.schedule_to_disconnect(next_id.clone());
                                // if next_id.0 == s_thru_id.0 {
                                eprintln!("TODO: We should not leave this swarm yet! 2");
                                swarm_swap.leave_when_joined =
                                    Some((s_candidate_name.clone(), next_id));
                                // } else {
                                //     let _ = to_gnome_mgr
                                //         .send(ToGnomeManager::LeaveSwarm(next_id))
                                //         .await;
                                // }
                            } else {
                                // We have no candidates ready to get swapped
                                // TODO: In future sometimes we will be forced to swap someone
                                eprintln!("But there are no swarms ready to be swapped");
                                continue;
                            }
                        }
                        eprintln!("my_name: {}(candidate: {})", my_name, s_candidate_name);
                        let mut force_start = false;
                        if !own_swarm_started && s_candidate_name == my_name {
                            force_start = true;
                            eprintln!(
                                "Oh, seems like my swarm is already there, I'll just join it"
                            );
                            // own_swarm_started = true;
                        }
                        let no_of_conn_sw = app_mgr.number_of_connected_swarms();
                        eprintln!(
                            "no of conn swarms: {} <= {} max_conn_swarms?",
                            no_of_conn_sw, config.max_connected_swarms
                        );
                        if no_of_conn_sw <= config.max_connected_swarms || force_start {
                            eprintln!("Joining {}", s_candidate_name);
                            let _ = to_gnome_mgr
                                .send(ToGnomeManager::JoinSwarm(
                                    s_candidate_name.clone(),
                                    None,
                                    // Some(g_thru_id),
                                ))
                                .await;
                        }
                        // } else {
                        //     if let Some((expected_name, leave_pair)) =
                        //         swarm_swap.leave_when_joined.take()
                        //     {
                        //         // We have to drop candidate swarms if they come from a swarm
                        //         // we are about to drop.
                        //         swarm_swap.filter_out_candidates(leave_pair.1);
                        //         swarm_swap.is_leaving_a_swarm = Some(leave_pair.clone());
                        //         let _ = to_gnome_mgr
                        //             .send(ToGnomeManager::LeaveSwarm(leave_pair.1))
                        //             .await;
                        //         let _ = to_user
                        //             .send(ToApp::Disconnected(false, leave_pair.1, leave_pair.0))
                        //             .await;
                        //     }
                        // }
                    } else {
                        eprintln!("No candidates to swap in");
                        // If there is no new SwarmName we check inquiry_cooldown
                        // flag.
                        if !swarm_swap.is_cooldown()
                        // && app_mgr.number_of_connected_swarms() >= config.max_connected_swarms
                        {
                            eprintln!("Maybe I'll ask for some swarms to swap in");
                            // If it is false we query existing swarms, excluding
                            // the one that is ready to get swapped, to provide a list
                            // of neighboring SwarmNames.
                            let s_i_opt = if let Some((_s_name, s_id)) = swap_id_opt {
                                Some(s_id)
                            } else {
                                None
                            };
                            let _ = to_app_mgr
                                .send(ToAppMgr::QueryForNeighboringSwarms(s_i_opt))
                                .await;
                        }
                        // If inquiry_cooldown flag is set we do nothing.
                    }
                }
                ToAppMgr::QueryForNeighboringSwarms(exclude_swarm_opt) => {
                    // TODO: find a way to circulate
                    eprintln!("Querying existing Swarms for their Swarm neighbors.");
                    let mapping = app_mgr.get_mapping();
                    let mut circulation_list = Vec::with_capacity(mapping.len());
                    if let Some(exclude_swarm) = exclude_swarm_opt {
                        for (s_id, _a_type) in mapping.into_values() {
                            if s_id.0 != exclude_swarm.0 {
                                circulation_list.push(s_id);
                            }
                        }
                    } else {
                        circulation_list = {
                            let mut a_list = Vec::new();
                            // mapping.into_values().collect()};
                            for (s_id, _a_t) in mapping.into_values() {
                                a_list.push(s_id);
                            }
                            a_list
                        };
                    };
                    if circulation_list.is_empty() {
                        eprintln!("We have no one to query for new SwarmNames");
                        if !swarm_swap.is_cooldown() {
                            eprintln!("Cooldown start 2");
                            executor
                                .spawn(start_a_timer(
                                    to_app_mgr.clone(),
                                    TimeoutType::Cooldown,
                                    Duration::from_secs(5),
                                ))
                                .detach();
                            swarm_swap.set_cooldown(true);
                        }
                        continue;
                    } else {
                        let query_id = circulation_list.pop().unwrap();
                        swarm_swap.set_query_list(circulation_list);
                        let _ = to_gnome_mgr
                            .send(ToGnomeManager::ProvideNeighboringSwarms(query_id))
                            .await;
                    }
                }
                ToAppMgr::StartNewSwarm(app_type, s_name) => {
                    // TODO
                    swarm_start_requested = Some((app_type, s_name.clone()));
                    eprintln!("I am supposed to start a swarm:{app_type:?} {s_name}");
                    let _ = to_gnome_mgr
                        .send(ToGnomeManager::JoinSwarm(s_name, None))
                        .await;
                }
                ToAppMgr::FromApp(LibRequest::RunningPolicies(s_name)) => {
                    eprintln!("we need to implement asking Gnome for runing policies");
                    if let Some(s_id) = app_mgr.get_swarm_id(&s_name) {
                        // TODO
                        let to_d_store = app_mgr.app_data_store.get(&s_id).unwrap();
                        let _ = to_d_store.send(ToAppData::RunningPoliciesReq).await;
                        // let _ = to_user.send(ToApp::RunningPolicies).await;
                    } else {
                        eprintln!("send anyway…");
                        let _ = to_user.send(ToApp::RunningPolicies(vec![])).await;
                    }
                }
                ToAppMgr::FromApp(LibRequest::RunningCapabilities(s_name)) => {
                    if let Some(s_id) = app_mgr.get_swarm_id(&s_name) {
                        // TODO
                        let to_d_store = app_mgr.app_data_store.get(&s_id).unwrap();
                        let _ = to_d_store.send(ToAppData::RunningCapabilitiesReq).await;
                        // let _ = to_user.send(ToApp::RunningPolicies).await;
                    } else {
                        eprintln!("send anyway…");
                        let _ = to_user.send(ToApp::RunningCapabilities(vec![])).await;
                    }
                }
                ToAppMgr::FromApp(LibRequest::RunningByteSets(s_name)) => {
                    if let Some(s_id) = app_mgr.get_swarm_id(&s_name) {
                        // TODO
                        let to_d_store = app_mgr.app_data_store.get(&s_id).unwrap();
                        let _ = to_d_store.send(ToAppData::RunningByteSetsReq).await;
                        // let _ = to_user.send(ToApp::RunningPolicies).await;
                    } else {
                        eprintln!("send anyway…");
                        let _ = to_user.send(ToApp::RunningByteSets(vec![])).await;
                    }
                }
                ToAppMgr::SearchSummary(summary) => {
                    // TODO: update storage policy
                    for (s_name, cid_vec) in summary {
                        app_mgr.update_swarm_search_state(&s_name, !cid_vec.is_empty());
                        app_mgr
                            .update_storage_policy_for(&s_name, &config.storage_rules, cid_vec)
                            .await;
                    }
                }
                ToAppMgr::FromApp(LibRequest::ChopFile(
                    s_id,
                    p_buf,
                    d_cast,
                    h_cast,
                    d_cast_id,
                    h_cast_id,
                )) => {
                    // TODO
                    let to_d_store = app_mgr.app_data_store.get(&s_id).unwrap();
                    executor
                        .spawn(chopping_task(
                            s_id,
                            p_buf,
                            app_mgr.to_app_mgr.clone(),
                            // to_d_store.clone(),
                            d_cast,
                            h_cast,
                            d_cast_id,
                            h_cast_id,
                        ))
                        .detach();
                }
                ToAppMgr::Quit => {
                    // eprintln!("\n\n\nQUIT\n\n\n");
                    quit_application = true;
                    let _res = to_gnome_mgr.send(ToGnomeManager::Quit).await;
                    eprintln!("AppMgr received Quit: {:?}", _res);
                    app_mgr.quit();
                    for app_data in app_mgr.app_data_store.values() {
                        // let _ = app_mgr.active_app_data.send(ToAppData::Terminate).await;
                        let _ = app_data.send(ToAppData::Terminate).await;
                    }
                    break;
                }
                ToAppMgr::NoOp => {
                    // if quit_application {
                    //     eprintln!("Received NoOp({t_type:?}) when about to quit app");
                    // }
                    // Do nothing
                }
            }
        }
    }
    // TODO: this does not work
    let _tr = _terminator.send(()).await;
    eprintln!("Done serving AppMgr {_tr:?}");
}

async fn serve_gnome_mgr_requests(
    from_gnome_mgr: AReceiver<FromGnomeManager>,
    to_app_mgr: ASender<ToAppMgr>,
) {
    //TODO: convert msgs from GMgr to ToAppMgr::FromGMgr
    while let Ok(request) = from_gnome_mgr.recv().await {
        let _ = to_app_mgr.send(ToAppMgr::FromGMgr(request)).await;
    }
}
async fn serve_app_data<'a>(
    _executor: Arc<Executor<'a>>,
    io_executor: Arc<Executor<'a>>,
    storage: PathBuf,
    max_pages_in_memory: usize,
    swarm_id: SwarmID, //TODO: in future swarm_id should be mutable!
    mut app_data: ApplicationData,
    app_data_send: ASender<ToAppData>,
    app_data_recv: AReceiver<ToAppData>,
    to_gnome_sender: ASender<ToGnome>,
    to_app_mgr_send: ASender<ToAppMgr>,
    to_search_enigne: ASender<SearchMsg>,
    to_user: ASender<ToApp>,
) {
    // eprintln!("{swarm_id} serve_app_data started");
    let mut s_storage = PathBuf::new();
    let mut missing_pages = (0, HashMap::new());
    // TODO: Understand & implement Tiny Pointers for efficient data storage in RAM
    // TODO: RAM management
    // We will receive a maximum number of page slots available to us.
    // used_memory_slots should always track how many pages we have loaded into memory,
    // and it can never exceed maximum number of page slots.
    //
    // There can be multiple states our ApplicationData can be in:
    // - Datastore - we store all root hashes of every Content
    // - MainPages - we store MainPage of each Content in a Swarm (and all its bottom hashes)
    // - AllPages - we store all Pages in memory
    // Those are base states that we can expand on. For example MainPages can also have
    // some Contents fully loaded into memory, even Datastore state can have some Contents
    // fully loaded in memory.
    // Datastore level is not counted in used_memory_pages.
    // If we have loaded a Content into memory, for every Page we increase used_memory_pages.
    // We also increase it by one for every 128-element-chunk of its size
    //  to account for bottom hashes using memory. (128 elements * 8 bytes hash = 1024 bytes)
    //
    // This service monitors how many memory page slots we have remaining and decide how to
    // store data. If it needs to unload some pages from memory, then selected pages are
    // being sent for on-disk storage, if given swarm has storage policy defined to do so.
    // If we do not need to store it on-disk we can simply discard this data and only keep
    // root hash or root hash and main page.
    //
    // We need to add memory_pages_used attribute to Substore and to Content.
    // We also need to define a Datastore function that provides total amount
    // of used memory pages.
    // It is Datastore's responsibility to count in how many page slots Contents use
    // for storing bottom hashes, Content does not take these into account when
    // providing it's memory usage.
    //
    // TODO: update used memory pages when adding/removing pages!
    //
    // TODO: We need a mechanism to load/unload Contents pages between disk and memory,
    // when needed.
    // Initial idea is to only load up to Datastore level.
    // For an active Swarm we might load all bottom hashes. If a swarm becomes active
    // it can have increased value of max_pages_in_memory. When it is deactivated
    // that number falls back to previous value and if needed Contents are being unloaded
    // from memory until used_memory_slots <= max_pages_in_memory.
    //
    // When user selects a Content, we need to present some data.
    // But we only need to load a handful of pages, so we load only pages that can fit onto
    // screens Selector view. If a user flips Selector to display a different set of
    // Pages we send another request to load those pages into memory.
    // When used_memory_pages has crossed max_pages_in_memory we immediately start
    // cleanup process in order to free some memory slots.
    // Contents that are unloaded from memory are being stored to disk if necessary.
    //
    // TODO: build logic to decide whether or not we should store
    //  this Swarm's data on disk and if so, which parts of it (maybe all?)
    // This should be merged with application logic
    // let mut store_on_disk = false;
    let mut swarm_name = SwarmName::new(GnomeId::any(), "".to_string()).unwrap();
    // eprintln!("Storage root app data: {:?}", storage);
    let mut b_cast_origin: HashMap<CastID, ASender<CastData>> = HashMap::new();
    let mut m_cast_origin: HashMap<CastID, ASender<CastData>> = HashMap::new();
    let mut link_with_transform_info: Option<ContentID> = None;
    // let mut b_req_sent = false;
    // let mut m_req_sent = false;
    let mut i_am_founder = false;
    // let mut next_val = 0;
    let mut datastore_sync: Option<(u16, HashMap<u16, Vec<(DataType, u64)>>)> =
        Some((0, HashMap::new()));
    // let sleep_time = Duration::from_millis(32);
    let mut active_reads: HashMap<ContentID, ReadState> = HashMap::new();
    let mut incomplete_bottom_hashes = HashMap::new();
    while let Ok(resp) = app_data_recv.recv().await {
        match resp {
            // TODO: We should always assume to be out of sync
            // ToAppData::AppType => {
            //     let _ = to_app_mgr_send
            //         .send(ToAppMgr::FromDatastore(
            //             // requestor,
            //             LibResponse::AppType(swarm_id, swarm_name.clone(), app_data.app_type),
            //         ))
            //         .await;
            // }
            ToAppData::MyName(s_name) => swarm_name = s_name,
            ToAppData::SwarmReady(s_name, am_i_founder) => {
                eprintln!("ToAppData::SwarmReady {s_name}");
                i_am_founder = am_i_founder;
                swarm_name = s_name.clone();
                s_storage = storage.join(s_name.to_path());
                let dsync_store = storage.clone();
                let _ = dsync_store.join("datastore.sync");
                if s_storage.exists() {
                    eprintln!("{s_storage:?} exists");
                    app_data = read_datastore_from_disk(
                        s_storage.clone(), // dsync_store.clone(),
                        // app_data_send.clone(),
                        app_data.autosave,
                        app_data.policy.0.clone(),
                    )
                    .await;
                } else {
                    eprintln!("{:?} does not exist", dsync_store);
                    // ApplicationData::new(AppType::Catalog)
                };
                // TODO: spawn a task to load datastore from disk into memory for
                //       comparison with Swarm's datastore
                if s_storage.exists() {
                    // store_on_disk = true;
                    eprintln!("Swarm storage at: {:?}", s_storage);
                    // TODO: now we need to compare what we have on disk with Swarm
                } else {
                    // store_on_disk = true;
                    // TODO: decide if we should create a dir (possibly after syncing)
                    eprintln!("Creating Swarm storage at: {:?}", s_storage);
                    let _ = create_dir_all(s_storage.clone()).await;
                }
                //TODO: logic for disk storage verification against swarm
                //
                // If we have some data on disk we send only Datastore request
                // once we receive it, we compare received value
                // against what we store on disk.
                // If they match, we read data from disk,
                // if they differ, we find out what is the difference and send
                // requests to neighbors for missing data.
                // All other data that matches is being read from disk.
                //
                // And if we do not have data on disk we follow the same route
                // as if we had some data on disk, but it was all invalid,
                // so maximum difference.

                let sync_requests: Vec<SyncRequest> = vec![
                    SyncRequest::RootHash,
                    // SyncRequest::AllFirstPages(Some(vec![0])),
                    // SyncRequest::Hashes(0, vec![]),
                    // SyncRequest::Hashes(1, vec![]),
                    // SyncRequest::Hashes(2, vec![]),
                    // SyncRequest::Hashes(3, vec![]),
                    // SyncRequest::AllPages(vec![0, 1, 2, 3]),
                ];

                let _ = to_gnome_sender
                    .send(ToGnome::AskData(
                        GnomeId::any(),
                        None,
                        NeighborRequest::Custom(
                            SYNC_REQUEST,
                            CastData::new(serialize_requests(sync_requests)).unwrap(),
                        ),
                    ))
                    .await;
            }
            ToAppData::StartUnicast => {
                let res = to_gnome_sender
                    .send(ToGnome::StartUnicast(GnomeId(15561580566906229863)))
                    .await;
                eprintln!("UnicastReq: {:?}", res);
            }
            ToAppData::StartBroadcast => {
                let _res = to_gnome_sender.send(ToGnome::StartBroadcast).await;
                // b_req_sent = res.is_ok();
            }
            ToAppData::StartMulticast => {
                eprintln!("ToAppData::StartMulticast");
                let _res = to_gnome_sender.send(ToGnome::StartMulticast).await;
                // m_req_sent = res.is_ok();
            }
            ToAppData::UnsubscribeBroadcast(c_id) => {
                let _res = to_gnome_sender
                    .send(ToGnome::UnsubscribeBroadcast(c_id))
                    .await;
                // b_req_sent = res.is_ok();
            }
            ToAppData::SubscribeMulticast(c_id) => {
                let _res = to_gnome_sender
                    .send(ToGnome::SubscribeMulticast(c_id))
                    .await;
                // m_req_sent = res.is_ok();
            }
            ToAppData::UnsubscribeMulticast(c_id) => {
                let _res = to_gnome_sender
                    .send(ToGnome::UnsubscribeMulticast(c_id))
                    .await;
                // m_req_sent = res.is_ok();
            }
            ToAppData::EndBroadcast(c_id) => {
                eprintln!("ToAppData::EndBroadcast");
                if let Some(_sender) = b_cast_origin.remove(&c_id) {
                    // eprintln!("Some");
                    let _res = to_gnome_sender.send(ToGnome::EndBroadcast(c_id)).await;
                    // b_req_sent = res.is_ok();
                    // b_cast_origin = None;
                } else {
                    // eprintln!("None");
                }
            }
            ToAppData::EndMulticast(c_id) => {
                eprintln!("ToAppData::EndMulticast");
                if let Some(_sender) = m_cast_origin.remove(&c_id) {
                    // eprintln!("Some");
                    let res = to_gnome_sender.send(ToGnome::EndMulticast(c_id)).await;
                    // m_req_sent = res.is_ok();
                    // m_cast_origin = None;
                } else {
                    // eprintln!("None");
                }
            }
            ToAppData::SendToBCastSource(bc_id, data) => {
                eprintln!("ToAppData::SendToBCastSource {:?}", bc_id);
                let _ = to_gnome_sender
                    .send(ToGnome::SendToBCastSource(bc_id, data))
                    .await;
            }
            ToAppData::SendToMCastSource(bc_id, data) => {
                eprintln!("ToAppData::SendToMCastSource {:?}", bc_id);
                let _ = to_gnome_sender
                    .send(ToGnome::SendToMCastSource(bc_id, data))
                    .await;
            }
            ToAppData::AppendShelledDatas(c_id, hash_data, data_vec) => {
                eprintln!("evaluating AppendShelledDatas");
                if let Ok((_d_type, pre_hash)) = app_data.content_root_hash(c_id) {
                    //TODO: here we need to calculate root hash
                    let mut c = app_data.shell(c_id).unwrap();
                    let mut next_data_idx = c.len();
                    // for h in c.data_hashes() {
                    //     eprintln!("Original hashes: {:?},len: {}", h.to_be_bytes(), c.len());
                    // }
                    let bytes = hash_data.clone().bytes();
                    for hash_bytes in bytes.chunks_exact(8) {
                        // eprintln!("Pushing hash: {:?}", hash_bytes);
                        let _ = c.push_data(Data::empty(u64::from_be_bytes(
                            hash_bytes.try_into().unwrap(),
                        )));
                        for _h in c.data_hashes() {
                            // eprintln!("New hashes: {:?}", h.to_be_bytes());
                        }
                        // eprintln!("Len: {}", c.len());
                    }
                    let post_hash = c.hash();
                    // eprintln!("Post hash calculated: {:?}", post_hash.to_be_bytes());
                    let reqs = SyncRequirements {
                        pre: vec![(c_id, pre_hash)],
                        post: vec![(c_id, post_hash)],
                    };
                    let msg = SyncMessage::new(
                        SyncMessageType::AppendShelledDatas(c_id),
                        reqs,
                        hash_data,
                    );
                    let parts = msg.into_parts();
                    for part in parts {
                        eprintln!("ToGnome::AddData");
                        let _ = to_gnome_sender.send(ToGnome::AddData(part)).await;
                    }
                    let reqs = SyncRequirements {
                        pre: vec![(c_id, post_hash)],
                        post: vec![(c_id, post_hash)],
                    };
                    for data in data_vec {
                        let msg = SyncMessage::new(
                            SyncMessageType::UpdateData(c_id, next_data_idx),
                            reqs.clone(),
                            data,
                        );
                        next_data_idx += 1;
                        // eprintln!("pre_req: {:?}", reqs.pre);
                        // eprintln!("post_req: {:?}", reqs.post);
                        let parts = msg.into_parts();
                        // eprintln!("Parts count: {}", parts.len());
                        for part in parts {
                            // eprintln!("SyncData len: {}", part.len());
                            eprintln!("ToGnome::AddData 2");
                            let _ = to_gnome_sender.send(ToGnome::AddData(part)).await;
                        }
                    }
                }
            }
            ToAppData::AppendContent(d_type, data) => {
                if let Some(next_id) = app_data.next_c_id() {
                    eprintln!("AppendContent: {:?}", data);
                    let pre: Vec<(ContentID, u64)> = vec![(next_id, 0)];
                    let post: Vec<(ContentID, u64)> = vec![(next_id, data.get_hash())];
                    //TODO: we push this 0 to inform Content::from that we are dealing
                    // Not with a Content::Link, which is 255 but with Content::Data,
                    // whose DataType = 0
                    // We should probably send this in SyncMessage header instead
                    // let mut bytes = vec![0];
                    // bytes.append(&mut data.bytes());
                    // let data = Data::new(bytes).unwrap();
                    let reqs = SyncRequirements { pre, post };
                    let msg = SyncMessage::new(SyncMessageType::AppendContent(d_type), reqs, data);
                    let parts = msg.into_parts();
                    for part in parts {
                        let _ = to_gnome_sender.send(ToGnome::AddData(part)).await;
                    }
                    // next_val += 1;
                }
            }
            ToAppData::AppendMultipleContents(tch_pairs) => {
                eprintln!("AppData got AppendMultipleContents {}", tch_pairs.len());
                let c_pairs_per_msg = 113;
                let tch_iter = tch_pairs.chunks_exact(c_pairs_per_msg);
                let mut chunks = vec![];
                let rem = tch_iter.remainder();
                for p_chunk in tch_iter {
                    chunks.push(p_chunk);
                }
                if !rem.is_empty() {
                    chunks.push(rem);
                }
                if let Some(mut next_id) = app_data.next_c_id() {
                    // TODO: be more precise
                    let c_len = chunks.len();
                    if next_id as usize + chunks.len() * c_pairs_per_msg <= u16::MAX as usize {
                        for chunk in chunks {
                            eprintln!("AppendMultipleContents x{}", c_len);

                            let pre: Vec<(ContentID, u64)> = vec![(next_id, 0)];
                            next_id = next_id + (chunk.len() as u16);
                            let post: Vec<(ContentID, u64)> = vec![];
                            let mut bytes = Vec::with_capacity(1024);
                            for (d_type, d_hash) in chunk {
                                bytes.push(d_type.byte());
                                for bt in d_hash.to_be_bytes() {
                                    bytes.push(bt);
                                }
                            }
                            let reqs = SyncRequirements { pre, post };
                            eprintln!("AppendMC Data len:{}", bytes.len());
                            let data = Data::new(bytes).unwrap();
                            let msg = SyncMessage::new(
                                SyncMessageType::AppendMultipleContents,
                                reqs,
                                data,
                            );
                            let parts = msg.into_parts();
                            eprintln!(
                                "AppData sending SyncMsg::AppMC to gnome in parts: {}",
                                parts.len()
                            );
                            for part in parts {
                                eprintln!("Sending part len: {}", part.len());
                                let _ = to_gnome_sender.send(ToGnome::AddData(part)).await;
                            }
                        }
                    }
                }
            }
            ToAppData::AppendData(c_id, data) => {
                let pre_hash = app_data.content_root_hash(c_id).unwrap();
                // eprintln!("Initial AppendData PRE hash: {}", pre_hash.1);
                // let bottom_hashes = app_data.content_bottom_hashes(c_id).unwrap();
                // eprintln!("Initial AppendData bottom hashes: {:?}", bottom_hashes);
                let pre: Vec<(ContentID, u64)> = vec![(c_id, pre_hash.1)];
                let append_result = app_data.append_data(c_id, data);
                let post: Vec<(ContentID, u64)> = vec![(c_id, append_result.unwrap())];
                // eprintln!("Initial AppendData POST hash: {}", post[0].1);
                let data = app_data.pop_data(c_id).unwrap();
                // let bottom_hashes = app_data.content_bottom_hashes(c_id).unwrap();
                // eprintln!("Restored AppendData bottom hashes: {:?}", bottom_hashes);
                // let pre_hash = app_data.content_root_hash(c_id).unwrap();
                // eprintln!("Later AppendData PRE hash: {}", pre_hash.1);
                //TODO: we push this 0 to inform Content::from that we are dealing
                // Not with a Content::Link, which is 255 but with Content::Data,
                // whose DataType = 0
                // We should probably send this in SyncMessage header instead
                // let mut bytes = vec![0];
                // bytes.append(&mut data.bytes());
                // let data = Data::new(bytes).unwrap();
                let reqs = SyncRequirements { pre, post };
                let msg = SyncMessage::new(SyncMessageType::AppendData(c_id), reqs, data);
                let parts = msg.into_parts();
                for part in parts {
                    let _ = to_gnome_sender.send(ToGnome::AddData(part)).await;
                }
            }
            // A local request from application to synchronize with swarm
            ToAppData::UpdateData(c_id, d_id, data) => {
                //TODO:serve this
                eprintln!(
                    "Got ToAppData::UpdateData({}, {}, Dlen: {}, DHash: {})",
                    c_id,
                    d_id,
                    data.len(),
                    data.get_hash()
                );
                let pre_hash = app_data.content_root_hash(c_id).unwrap();
                let pre: Vec<(ContentID, u64)> = vec![(c_id, pre_hash.1)];
                let mut hollow_c = app_data.shell(c_id).unwrap();
                let update_result = hollow_c.update_data(d_id, Data::empty(data.get_hash()));
                // let update_result = app_data
                //     // .update_data(c_id, d_id, )
                //     .update_data(c_id, d_id, data.clone());
                if update_result.is_err() {
                    let err = update_result.err().unwrap();
                    eprintln!("Failed to update: {}", err);
                    return;
                }
                // let prev_data = update_result.unwrap();
                let post_hash = hollow_c.hash();
                let post: Vec<(ContentID, u64)> = vec![(c_id, post_hash)];
                // let _res = app_data.update_data(c_id, d_id, prev_data);
                let reqs = SyncRequirements { pre, post };
                let msg = SyncMessage::new(SyncMessageType::UpdateData(c_id, d_id), reqs, data);
                let parts = msg.into_parts();
                for part in parts {
                    let _ = to_gnome_sender.send(ToGnome::AddData(part)).await;
                }
            }
            ToAppData::RemoveData(c_id, d_id) => {
                //TODO:serve this
                // eprintln!("Got ToAppData::RemoveData({}, {})", c_id, d_id,);
                let mut shell = app_data.shell(c_id).unwrap();
                // eprintln!("Bottom hashes before remove: {:?}", shell.data_hashes());
                let pre_hash = shell.hash();
                // let pre_hash = app_data.content_root_hash(c_id).unwrap();
                let pre: Vec<(ContentID, u64)> = vec![(c_id, pre_hash)];
                let _prev_data = shell.remove_data(d_id).unwrap();
                // eprintln!("Bottom hashes after remove: {:?}", shell.data_hashes());
                let post_hash = shell.hash();
                let b_hashes = shell.data_hashes();
                let mut a_tree = ContentTree::empty(0);
                for hash in b_hashes {
                    let _ = a_tree.append(Data::empty(hash));
                }
                let a_hash = a_tree.hash();
                if a_hash != post_hash {
                    panic!(
                        "ERR: hash after remove_data: {} != {} (append hash)",
                        post_hash, a_hash
                    );
                }
                // let post_hash = app_data.content_root_hash(c_id).unwrap();
                let post: Vec<(ContentID, u64)> = vec![(c_id, post_hash)];
                // let _res = app_data.insert_data(c_id, d_id, prev_data);
                let reqs = SyncRequirements { pre, post };
                let msg = SyncMessage::new(
                    SyncMessageType::RemoveData(c_id, d_id),
                    reqs,
                    Data::empty(0),
                );
                let parts = msg.into_parts();
                for part in parts {
                    let _ = to_gnome_sender.send(ToGnome::AddData(part)).await;
                }
            }
            // A local request from application to synchronize with swarm
            ToAppData::ChangeContent(c_id, d_type, data_vec) => {
                change_content_task(
                    c_id,
                    d_type,
                    data_vec,
                    &mut app_data,
                    &app_data_send,
                    &to_gnome_sender,
                )
                .await
            }
            ToAppData::AppDefined(app_msg) => {
                let _ = app_defined_request_task(app_msg, &to_gnome_sender).await;
            }

            ToAppData::ChangeDiameter(new_diameter) => {
                eprintln!("Requesting gnome to change diameter to:{}", new_diameter);
                let _ = to_gnome_sender
                    .send(ToGnome::ChangeDiameter(new_diameter))
                    .await;
            }
            ToAppData::ListNeighbors => {
                eprintln!("Requesting neighbors from gnome");
                let _ = to_gnome_sender.send(ToGnome::ListNeighbors).await;
            }
            ToAppData::TransformLinkRequest(_sync_data) => {
                eprintln!("Sending TransformLinkRequest to gnome");
                if let Some(c_id) = link_with_transform_info {
                    let sync_data = SyncData::new(c_id.to_be_bytes().into()).unwrap();
                    let _ = to_gnome_sender
                        .send(ToGnome::Reconfigure(0, sync_data))
                        .await;
                    link_with_transform_info = None;
                } else {
                    eprintln!("No link with TransformInfo defined for transformation to begin");
                }
            }
            ToAppData::TransformLink(signed_by, s_data) => {
                eprintln!("Received TransformLink from {}", signed_by);
                //TODO: verify that singed_by can perform this op
                let s_bytes = s_data.bytes();
                let c_id = u16::from_be_bytes([s_bytes[0], s_bytes[1]]);
                let result = app_data.transform_link(c_id);
                eprintln!("Link transformation result: {:?}", result);
            }
            ToAppData::BroadcastSend(_id, c_data) => {
                if let Some(sender) = b_cast_origin.get(&_id) {
                    // let (_bcast_id, bcast_send) = m_cast_origin.clone().unwrap();
                    let send_res = sender.send(c_data).await;
                    if !send_res.is_ok() {
                        //     eprintln!("Sent MCast data");
                        // } else {
                        eprintln!("FAILED to send BCast data: {}", send_res.err().unwrap());
                    }
                } else {
                    eprintln!("Unable to upload - no active broadcast.");
                    // if !m_req_sent {
                    //     eprintln!("Requesting broadcast channel.");
                    //     let res = to_gnome_sender.send(ToGnome::StartBroadcast).await;
                    //     m_req_sent = res.is_ok();
                    // }
                }
                // eprint!("AppData BCast sent");
            }
            ToAppData::MulticastSend(_id, c_data) => {
                if let Some(sender) = m_cast_origin.get(&_id) {
                    // let (_bcast_id, bcast_send) = m_cast_origin.clone().unwrap();
                    let send_res = sender.send(c_data).await;
                    if !send_res.is_ok() {
                        //     eprintln!("Sent MCast data");
                        // } else {
                        eprintln!("FAILED to send MCast data: {}", send_res.err().unwrap());
                    }
                } else {
                    eprintln!("Unable to upload - no active multicast.");
                    // if !m_req_sent {
                    //     eprintln!("Requesting multicast channel.");
                    //     let res = to_gnome_sender.send(ToGnome::StartBroadcast).await;
                    //     m_req_sent = res.is_ok();
                    // }
                }
            }
            ToAppData::Response(GnomeToApp::Neighbors(s_id, neighbors)) => {
                let _ = to_app_mgr_send
                    .send(ToAppMgr::NeighborsListing(s_id, neighbors))
                    .await;
            }
            ToAppData::SendFirstPage(n_id, c_id, data) => {
                let (data_type, len) = app_data.get_type_and_len(c_id).unwrap();
                let sync_response = SyncResponse::Page(c_id, data_type, 0, len, data);
                // println!("Sending bytes: {:?}", bytes);
                let res = to_gnome_sender
                    .send(ToGnome::SendData(
                        n_id,
                        NeighborResponse::Custom(
                            SYNC_RESPONSE,
                            CastData::new(sync_response.serialize()).unwrap(),
                        ),
                    ))
                    .await;
                if res.is_ok() {
                    eprintln!("SFP Main page of {} sent successfully.", c_id,);
                }
            }
            ToAppData::ReadAllFirstPages(requestor, range_opt) => {
                let mut first_pages_vec = vec![];
                let mut len = 0;
                let last_used_idx = if let Some(idx) = app_data.next_c_id() {
                    if idx > 0 {
                        len = idx - 1;
                        Some(idx - 1)
                    } else {
                        len = u16::MAX;
                        None
                    }
                } else {
                    Some(u16::MAX)
                };
                if let Some(last_used_idx) = last_used_idx {
                    let (first_idx, last_idx) = if let Some((f, l)) = range_opt {
                        if l < f {
                            let difference = f - l;
                            (len.saturating_sub(difference - 1), len - 1)
                        } else if f > last_used_idx {
                            (1, 0)
                        } else {
                            (f, l.min(last_used_idx))
                        }
                    } else {
                        (1, last_used_idx)
                    };

                    for c_id in first_idx..=last_idx {
                        if let Ok((d_type, _len)) = app_data.get_type_and_len(c_id) {
                            if let Ok(first_page) = app_data.read_data(c_id, 0) {
                                first_pages_vec.push((c_id, d_type, first_page));
                            }
                        }
                    }
                }

                match requestor {
                    Requestor::App => {
                        let _ = to_app_mgr_send
                            .send(ToAppMgr::FromDatastore(
                                // requestor,
                                LibResponse::FirstPages(swarm_id, first_pages_vec),
                            ))
                            .await;
                    }
                    Requestor::Search => {
                        eprintln!("Sending reply to Search engine");
                        let _ = to_search_enigne
                            .send(SearchMsg::FirstPages(
                                swarm_id,
                                swarm_name.clone(),
                                first_pages_vec,
                            ))
                            .await;
                    }
                }
            }
            ToAppData::Response(GnomeToApp::Block(_id, data, singed_by)) => {
                response_task(
                    // id,
                    data,
                    singed_by,
                    &mut app_data,
                    &to_app_mgr_send,
                    swarm_id,
                    &mut missing_pages,
                )
                .await
            }
            //TODO: CustomResponse & CustomRequest
            // should be handled externally by App
            // or they should not be called Custom
            ToAppData::CustomRequest(m_type, neighbor_id, cast_data) => {
                custom_request_task(
                    m_type,
                    neighbor_id,
                    cast_data,
                    &mut app_data,
                    &to_app_mgr_send,
                    &to_gnome_sender,
                    swarm_id,
                )
                .await
            }
            ToAppData::CustomResponse(m_type, _neighbor_id, cast_data) => {
                // eprintln!(
                //     "Got CustomResponse: {} {} {:?}",
                //     m_type, _neighbor_id, cast_data
                // );
                custom_response_task(
                    m_type,
                    _neighbor_id,
                    cast_data,
                    &mut datastore_sync,
                    &to_app_mgr_send,
                    swarm_id,
                    &mut app_data,
                    &mut active_reads,
                    &mut incomplete_bottom_hashes,
                    &swarm_name,
                    &to_gnome_sender,
                    &s_storage,
                    i_am_founder,
                    max_pages_in_memory,
                    &app_data_send,
                    &to_search_enigne,
                )
                .await
            }

            ToAppData::ReadAllPages(requestor, c_id) => {
                read_data_task(
                    requestor,
                    &storage,
                    c_id,
                    0,
                    None,
                    &mut active_reads,
                    &datastore_sync,
                    &to_app_mgr_send,
                    swarm_id,
                    &mut app_data,
                    &swarm_name,
                    &to_gnome_sender,
                    &app_data_send,
                    &to_search_enigne,
                )
                .await
            }
            ToAppData::ReadPagesRange(requestor, c_id, p_start, p_end) => {
                read_data_task(
                    requestor,
                    &storage,
                    c_id,
                    p_start,
                    Some(p_end),
                    &mut active_reads,
                    &datastore_sync,
                    &to_app_mgr_send,
                    swarm_id,
                    &mut app_data,
                    &swarm_name,
                    &to_gnome_sender,
                    &app_data_send,
                    &to_search_enigne,
                )
                .await
            }
            ToAppData::ReadNextChunk(requestor, c_id, starting_page) => {
                read_data_task(
                    requestor,
                    &storage,
                    c_id,
                    starting_page,
                    None,
                    &mut active_reads,
                    &datastore_sync,
                    &to_app_mgr_send,
                    swarm_id,
                    &mut app_data,
                    &swarm_name,
                    &to_gnome_sender,
                    &app_data_send,
                    &to_search_enigne,
                )
                .await
            }
            ToAppData::ReadCancel(c_id) => {
                active_reads.remove(&c_id);
            }
            ToAppData::ReadRefresh(mut c_ids) => {
                let (c_id, d_type) = c_ids.remove(0);
                if let Some(rs) = active_reads.get(&c_id) {
                    let missing_pages = rs.what_is_missing();
                    if !missing_pages.is_empty() {
                        let sync_request = SyncRequest::Pages(c_id, d_type, missing_pages);
                        let _ = to_gnome_sender
                            .send(ToGnome::AskData(
                                GnomeId::any(),
                                None,
                                NeighborRequest::Custom(
                                    SYNC_REQUEST,
                                    CastData::new(serialize_requests(vec![sync_request])).unwrap(),
                                ),
                            ))
                            .await;
                    }
                }
                if !c_ids.is_empty() {
                    let _ = app_data_send.send(ToAppData::ReadRefresh(c_ids)).await;
                }
            }
            ToAppData::BCast(s_id, c_id, recv) => {
                let _ = to_user.send(ToApp::BCast(s_id, c_id, recv)).await;
            }
            ToAppData::BCastOrigin(s_id, c_id, send, recv) => {
                if swarm_id == s_id {
                    b_cast_origin.insert(c_id, send.clone());
                }
                let _ = to_user
                    .send(ToApp::BCastOrigin(s_id, c_id, send, recv))
                    .await;
                // to_app_mgr_send
                //     .send(ToAppMgr::FromDatastore(LibResponse::BroadCastOrigin(
                //         s_id, c_id, send, recv,
                //     )))
                //     .await;
            }
            ToAppData::MCast(s_id, c_id, recv) => {
                let _ = to_user.send(ToApp::MCast(s_id, c_id, recv)).await;
            }
            ToAppData::MCastOrigin(s_id, c_id, send, recv) => {
                if swarm_id == s_id {
                    m_cast_origin.insert(c_id, send.clone());
                }
                let _ = to_user
                    .send(ToApp::MCastOrigin(s_id, c_id, send, recv))
                    .await;
                // to_app_mgr_send
                //     .send(ToAppMgr::FromDatastore(LibResponse::MultiCastOrigin(
                //         s_id, c_id, send, recv,
                //     )))
                //     .await;
            }
            // ToAppData::BCastData(c_id, c_data) => {
            //     // TODO: serve this
            //     if c_id == CastID(255) {
            //         eprintln!("Got BCData on 255 channel");
            //         let a_msg_res = parse_cast(c_data);
            //         if let Ok(a_msg) = a_msg_res {
            //             let upd_res = app_data.update_transformative_link(
            //                 a_msg.is_hash,
            //                 a_msg.content_id,
            //                 a_msg.part_no,
            //                 a_msg.total_parts,
            //                 a_msg.data,
            //             );
            //             // println!("update_transformative_link result: {:?}", upd_res);
            //             if let Ok((d_type, missing_hashes, missing_data)) = upd_res {
            //                 //TODO: request hashes if missing not empty
            //                 if !missing_hashes.is_empty() {
            //                     //TODO: there can be multiple SyncRequests
            //                     eprintln!("Missing hashes: {:?}", missing_hashes);
            //                     let sync_request =
            //                         SyncRequest::Hashes(a_msg.content_id, missing_hashes);
            //                     let _ = to_gnome_sender
            //                         .send(ToGnome::AskData(
            //                             GnomeId::any(),
            //                             None,
            //                             NeighborRequest::Custom(
            //                                 SYNC_REQUEST,
            //                                 CastData::new(serialize_requests(vec![sync_request]))
            //                                     .unwrap(),
            //                             ),
            //                         ))
            //                         .await;
            //                 }
            //                 if !missing_data.is_empty() {
            //                     //TODO: there can be multiple SyncRequests
            //                     eprintln!("Missing data: {:?}", missing_data);
            //                     let sync_request =
            //                         SyncRequest::Pages(a_msg.content_id, d_type, missing_data);
            //                     let _ = to_gnome_sender
            //                         .send(ToGnome::AskData(
            //                             GnomeId::any(),
            //                             None,
            //                             NeighborRequest::Custom(
            //                                 SYNC_REQUEST,
            //                                 CastData::new(serialize_requests(vec![sync_request]))
            //                                     .unwrap(),
            //                             ),
            //                         ))
            //                         .await;
            //                 }
            //             } else {
            //                 eprintln!("Unable to update: {:?}", upd_res);
            //             }
            //         } else {
            //             let c_data = a_msg_res.err().unwrap();
            //             to_user.send(ToApp::BCastData(swarm_id, c_id, c_data)).await;
            //         }
            //     } else {
            //         to_user.send(ToApp::BCastData(swarm_id, c_id, c_data)).await;
            //     }
            // }
            // ToAppData::MCastData(c_id, c_data) => {
            //     to_user.send(ToApp::MCastData(swarm_id, c_id, c_data)).await;
            // }
            ToAppData::TimeoutSyncCheck => {
                if datastore_sync.is_some() {
                    // spawn(sync_timeout(app_data_send.clone()));
                    eprintln!("{} Sending SyncRequest::Datastore again", swarm_id);
                    let sync_requests: Vec<SyncRequest> = vec![SyncRequest::RootHash];
                    let _ = to_gnome_sender
                        .send(ToGnome::AskData(
                            GnomeId::any(),
                            None,
                            NeighborRequest::Custom(
                                SYNC_REQUEST,
                                CastData::new(serialize_requests(sync_requests)).unwrap(),
                            ),
                        ))
                        .await;
                }
            }
            // ToAppData::MemoryPagesUsed(additional_used_pages_count) => {
            //     used_pages = used_pages + additional_used_pages_count;
            // }
            // ToAppData::MemoryPagesFreed(freed_pages_count) => {
            //     used_pages = used_pages - freed_pages_count;
            // }
            ToAppData::RunMemoryUseAudit(time_period) => {
                // gradually ask each content for it’s memory usage
                let used_pages = app_data.contents.used_memory_pages_for(0);
                eprintln!("CID-0 mem pages used: {}", used_pages);
                let _ = app_data_send
                    .send(ToAppData::PartialAuditResult(
                        time_period,
                        used_pages,
                        0,
                        vec![(0, used_pages)],
                    ))
                    .await;
            }
            ToAppData::PartialAuditResult(
                time_period,
                mem_used_so_far,
                last_c_id_checked,
                mut usage,
            ) => {
                // check next ContentID & if all have been checked send
                // results back to ApplicationManager
                let next_c_id = last_c_id_checked + 1;
                if let Some(n_c_id) = app_data.next_c_id() {
                    if n_c_id == next_c_id {
                        // we’ve checked all Contents
                        if mem_used_so_far > max_pages_in_memory {
                            // sort usage vector
                            usage.sort_by(|a, b| b.1.cmp(&a.1));
                            let _ = app_data_send
                                .send(ToAppData::PurgePagesFromMemory(
                                    mem_used_so_far - max_pages_in_memory,
                                    usage,
                                ))
                                .await;
                        }
                        let _ = to_app_mgr_send
                            .send(ToAppMgr::FromDatastore(LibResponse::AuditResult(
                                swarm_id,
                                mem_used_so_far,
                                max_pages_in_memory,
                                time_period,
                            )))
                            .await;
                        continue;
                    }
                }
                let used_pages = app_data.contents.used_memory_pages_for(next_c_id);
                eprintln!(
                    "CID-{} mem pages used: {}",
                    next_c_id,
                    used_pages,
                    // app_data.contents.content_bottom_hashes(next_c_id).unwrap()
                );
                usage.push((next_c_id, used_pages));
                let _ = app_data_send
                    .send(ToAppData::PartialAuditResult(
                        time_period,
                        used_pages + mem_used_so_far,
                        next_c_id,
                        usage,
                    ))
                    .await;
            }
            ToAppData::PurgePagesFromMemory(purge_count, usage) => {
                eprintln!(
                    "{} We should free {} pages from memory",
                    swarm_id, purge_count
                );
                let purged = app_data
                    .unload_from_memory(
                        // &storage, &store_on_disk,
                        purge_count,
                        usage,
                    )
                    .await;
                eprintln!("{} Freed {} pages from memory", swarm_id, purged);
            }
            ToAppData::RunningPoliciesReq => {
                let _ = to_gnome_sender.send(ToGnome::RunningPolicies).await;
            }
            ToAppData::RunningCapabilitiesReq => {
                let _ = to_gnome_sender.send(ToGnome::RunningCapabilities).await;
            }
            ToAppData::RunningByteSetsReq => {
                let _ = to_gnome_sender.send(ToGnome::RunningByteSets).await;
            }
            ToAppData::SetHeapAutoForward(new_setting) => {
                app_data.set_heap_auto_forward(new_setting);
                if new_setting && !app_data.heap.is_empty() {
                    while let Some((app_msg, orig)) = app_data.heap.pop() {
                        let _ = to_app_mgr_send
                            .send(ToAppMgr::FromDatastore(LibResponse::HeapData(
                                swarm_id, app_msg, orig,
                            )))
                            .await;
                    }
                }
            }

            ToAppData::PeekHeap => {
                if let Some((app_msg, orig)) = app_data.heap.peek() {
                    let _ = to_app_mgr_send
                        .send(ToAppMgr::FromDatastore(LibResponse::HeapData(
                            swarm_id, app_msg, orig,
                        )))
                        .await;
                } else {
                    let _ = to_app_mgr_send
                        .send(ToAppMgr::FromDatastore(LibResponse::HeapEmpty(swarm_id)))
                        .await;
                }
            }
            ToAppData::PopHeap => {
                if let Some((app_msg, orig)) = app_data.heap.pop() {
                    let _ = to_app_mgr_send
                        .send(ToAppMgr::FromDatastore(LibResponse::HeapData(
                            swarm_id, app_msg, orig,
                        )))
                        .await;
                } else {
                    let _ = to_app_mgr_send
                        .send(ToAppMgr::FromDatastore(LibResponse::HeapEmpty(swarm_id)))
                        .await;
                }
            }
            ToAppData::PolicyNotMet(s_data) => {
                if let Some(s_msg) = app_data.process(s_data) {
                    // eprintln!("PolicyNotMet for {:?}", s_msg.m_type);
                    let _ = to_app_mgr_send
                        .send(ToAppMgr::FromDatastore(LibResponse::PolicyNotMet(
                            swarm_id,
                            s_msg.m_type,
                            s_msg.data,
                        )))
                        .await;
                }
            }
            ToAppData::PolicyNotMetRcfg(conf_id, _s_data) => {
                //TODO: build logic to handle this
                eprintln!("PolicyNotMet for Reconfigure({})", conf_id);
            }
            ToAppData::SetStoragePolicy(s_path, pol, c_ids) => {
                app_data.set_new_storage_policy(s_path, pol, c_ids);
            }
            ToAppData::StoreChopData(ch_data_vec) => {
                //TODO
                eprintln!("We've got some Data to store: {}", ch_data_vec.len());
                let store_output = app_data.store_chop_data(ch_data_vec);
                eprintln!("Storing complete {}", store_output.is_some());
                if let Some((c_id, c_tree)) = store_output {
                    if let Ok((app_t, e_hash)) = app_data.contents.get_root_content_typed_hash(c_id)
                    {
                        if app_t != DataType::Link && e_hash == c_tree.hash() {
                            let used_pages = {
                                if let Ok(data) = c_tree.read(0) {
                                    if data.is_empty() {
                                        1
                                    } else {
                                        c_tree.len()
                                    }
                                } else {
                                    0
                                }
                            };
                            eprintln!(
                                "We update Datastore, CID:{} mem:{} len:{}",
                                c_id,
                                used_pages,
                                c_tree.len()
                            );
                            if used_pages > 1 {
                                app_data
                                    .save_content_to_disk(
                                        c_id,
                                        Some(Content::Data(app_t, used_pages, c_tree.clone())),
                                    )
                                    .await;
                            }
                            let _ = app_data
                                .contents
                                .update(c_id, Content::Data(app_t, used_pages, c_tree));
                        }
                    }
                }
            }
            ToAppData::HandleChopCast(recv) => {
                _executor
                    .spawn(handle_chopcast(recv, app_data_send.clone()))
                    .detach();
            }
            ToAppData::Terminate => {
                eprintln!("AppData: Terminate");
                // TODO: determine whether or not we want to store this Swarm on disk
                // if store_on_disk {
                // TODO: pass parameters indicating what data to store
                if !swarm_name.founder.is_any() {
                    //TODO: use io_executor
                    store_data_on_disk(s_storage, app_data).await;
                }
                // }

                eprintln!("Done serving AppData");
                break;
            }
            _ => {
                eprintln!("Unserved by app: {:?}", resp);
            }
        }
        // let used_pages = app_data.contents.used_memory_pages();
    }
    let _ = to_search_enigne
        .send(SearchMsg::AppDataTerminated(swarm_id))
        .await;
}

async fn serve_swarm(
    executor: Arc<Executor<'_>>,
    // io_executor: Arc<Executor<'_>>,
    sleep_time: Duration,
    user_res: AReceiver<GnomeToApp>,
    to_app_data_send: ASender<ToAppData>,
) {
    loop {
        // sleep(sleep_time).await;
        Timer::after(sleep_time).await;
        while let Ok(resp) = user_res.try_recv() {
            // println!("SUR: {:?}", resp);
            match resp {
                GnomeToApp::SwarmReady(s_name, i_am_founder) => {
                    eprintln!("{} am I founder: {}", s_name, i_am_founder);
                    let _ = to_app_data_send
                        .send(ToAppData::SwarmReady(s_name, i_am_founder))
                        .await;
                }
                GnomeToApp::Broadcast(_s_id, c_id, recv_d) => {
                    let _ = to_app_data_send
                        .send(ToAppData::BCast(_s_id, c_id, recv_d))
                        .await;
                    // executor
                    //     .spawn(serve_broadcast(
                    //         c_id,
                    //         Duration::from_millis(100),
                    //         recv_d,
                    //         to_app_data_send.clone(),
                    //     ))
                    //     .detach();
                }
                GnomeToApp::Multicast(_s_id, c_id, recv_d) => {
                    let _ = to_app_data_send
                        .send(ToAppData::MCast(_s_id, c_id, recv_d))
                        .await;
                    // executor
                    //     .spawn(serve_multicast(
                    //         c_id,
                    //         Duration::from_millis(100),
                    //         recv_d,
                    //         to_app_data_send.clone(),
                    //     ))
                    //     .detach();
                }
                GnomeToApp::Unicast(_s_id, c_id, recv_d) => {
                    executor
                        .spawn(serve_unicast(c_id, Duration::from_millis(100), recv_d))
                        .detach();
                }
                GnomeToApp::BroadcastOrigin(_s_id, ref c_id, cast_data_send, cast_data_recv) => {
                    // to_user_send.
                    // executor
                    //     .spawn(serve_broadcast(
                    //         *c_id,
                    //         Duration::from_millis(100),
                    //         cast_data_recv,
                    //         to_app_data_send.clone(),
                    //     ))
                    //     .detach();
                    let _ = to_app_data_send
                        .send(ToAppData::BCastOrigin(
                            _s_id,
                            *c_id,
                            cast_data_send,
                            cast_data_recv,
                        ))
                        .await;
                }
                GnomeToApp::MulticastOrigin(_s_id, ref c_id, cast_data_send, cast_data_recv) => {
                    // executor
                    //     .spawn(serve_multicast(
                    //         *c_id,
                    //         Duration::from_millis(100),
                    //         cast_data_recv,
                    //         to_app_data_send.clone(),
                    //     ))
                    //     .detach();
                    let _ = to_app_data_send
                        .send(ToAppData::MCastOrigin(
                            _s_id,
                            *c_id,
                            cast_data_send,
                            cast_data_recv,
                        ))
                        .await;
                }
                GnomeToApp::UnicastOrigin(_s_id, c_id, send_d) => {
                    executor
                        .spawn(serve_unicast_origin(
                            c_id,
                            Duration::from_millis(500),
                            send_d,
                        ))
                        .detach();
                }
                GnomeToApp::BCastData(c_id, _data) => {
                    // TODO: convert it to local BCastMessage
                    // and apply to app_data
                    eprintln!("Got BCData from {}", c_id.0);
                }
                GnomeToApp::MCastData(c_id, _data) => {
                    // TODO: convert it to local BCastMessage
                    // and apply to app_data
                    eprintln!("Got MCData from {}", c_id.0);
                }
                GnomeToApp::BCastUplinkData(_c_id, data) => {
                    // TODO: send this to app
                    eprintln!("BCUData: {:?}", data);
                }
                GnomeToApp::MCastUplinkData(_c_id, data) => {
                    // TODO: send this to app
                    eprintln!("MCUData: {:?}", data);
                }
                GnomeToApp::Custom(is_request, m_type, gnome_id, data) => {
                    if is_request {
                        let _ = to_app_data_send
                            .send(ToAppData::CustomRequest(m_type, gnome_id, data))
                            .await;
                    } else {
                        let _ = to_app_data_send
                            .send(ToAppData::CustomResponse(m_type, gnome_id, data))
                            .await;
                    }
                    // println!("Got data from {}", gnome_id);
                }
                GnomeToApp::Reconfig(id, signed_by, sync_data) => match id {
                    0 => {
                        let _ = to_app_data_send
                            .send(ToAppData::TransformLink(signed_by, sync_data))
                            .await;
                    }
                    other => {
                        eprintln!("Unserved Reconfig from {}: {:?}", id, other);
                    }
                },
                GnomeToApp::PolicyNotMet(_s_data) => {
                    // TODO: parse s_data and send it back to App
                    let _ = to_app_data_send
                        .send(ToAppData::PolicyNotMet(_s_data))
                        .await;
                }
                GnomeToApp::PolicyNotMetRcfg(conf_id, _s_data) => {
                    // TODO: parse s_data and send it back to App
                    let _ = to_app_data_send
                        .send(ToAppData::PolicyNotMetRcfg(conf_id, _s_data))
                        .await;
                }
                _ => {
                    // println!("UNserved swarm data: {:?}", _res);
                    let _ = to_app_data_send.send(ToAppData::Response(resp)).await;
                }
            }
        }
    }
}

// TODO: Reuse this logic somewhere:
// async fn _test_ti_logic(){
//                 //TODO: send to AppMgr UploadData message
//                 // this logic should be moved to app mgr
//                 if b_cast_origin.is_none() {
//                     eprintln!("Unable to upload - no active broadcast.");
//                     if !b_req_sent {
//                         eprintln!("Requesting broadcast channel.");
//                         let res = to_gnome_sender.send(ToGnome::StartBroadcast).await;
//                         b_req_sent = res.is_ok();
//                     }
//                     continue;
//                 }
//                 let (broadcast_id, bcast_send) = b_cast_origin.clone().unwrap();
//                 // TODO: here we need to write a procedure for data upload
//                 // 1. Select data to upload
//                 // 2. Split data into 64MibiByte chunks
//                 //
//                 let d_type = DataType::from(7);
//                 let total_parts = 128;
//                 let big_chunks = vec![BigChunk(0, total_parts)];
//                 // Then for each big-chunk:
//                 for mut big_chunk in big_chunks.into_iter() {
//                     let description = content::Description::new(String::new()).unwrap();
//                     let missing_hashes = HashSet::new();
//                     let data_hashes = vec![];
//                     let mut data_vec = Vec::with_capacity(big_chunk.1 as usize);
//                     let mut hashes = Vec::with_capacity(big_chunk.1 as usize);
//                     eprintln!("// 3. Split big-chunk into 1024byte small-chunks");
//                     while let Some(small_chunk) = big_chunk.next() {
//                         // 4. Compute hash for each small-chunk
//                         hashes.push(small_chunk.get_hash());
//                         // TODO: build proper CastData from Data
//                         data_vec.push(small_chunk);
//                     }
//                     eprintln!("// 5. Compute root hash from previous hashes.");
//                     let root_hash = get_root_hash(&hashes);
//                     eprintln!("// 6. Instantiate TransformInfo");
//                     let ti = TransformInfo {
//                         d_type,
//                         size: 0,
//                         root_hash,
//                         broadcast_id,
//                         // description,
//                         missing_hashes,
//                         data_hashes,
//                         data: HashMap::new(),
//                     };

//                     eprintln!(
//                         "// 7. SyncMessage::Append as many Data::Link to Datastore as necessary"
//                     );
//                     if let Some(content_id) = app_data.next_c_id() {
//                         eprintln!("ContentID: {}", content_id);
//                         let pre: Vec<(ContentID, u64)> = vec![(content_id, 0)];
//                         let link = Content::Link(
//                             AppType::Catalog,
//                             SwarmName {
//                                 founder: GnomeId(u64::MAX),
//                                 name: String::new(),
//                             },
//                             u16::MAX,
//                             vec![],
//                             description,
//                             // Data::empty(0),
//                             Some(ti),
//                         );
//                         let link_hash = link.hash();
//                         // eprintln!("Link hash: {}", link_hash);
//                         let data = link.to_data().unwrap();
//                         // let link_reverse = data_to_link(data.clone()).unwrap();
//                         // eprintln!("Reverse link hash: {}", link_reverse.hash());
//                         // eprintln!("Link data: {:?}", data);
//                         // eprintln!("Data hash: {}", data.get_hash());
//                         let post: Vec<(ContentID, u64)> = vec![(content_id, link_hash)];
//                         let reqs = SyncRequirements { pre, post };
//                         let msg = SyncMessage::new(
//                             SyncMessageType::AppendContent(DataType::Link),
//                             reqs,
//                             data,
//                         );
//                         let parts = msg.into_parts();
//                         for part in parts {
//                             let _ = to_gnome_sender.send(ToGnome::AddData(part)).await;
//                         }
//                         //TODO: we need to set this upon receiving Gnome's confirmation
//                         link_with_transform_info = Some(content_id);
//                         // next_val += 1;
//                         eprintln!("// 8. For each Link Send computed Hashes via broadcast");
//                         let (done_send, done_recv) = unbounded();
//                         let mut hash_bytes = vec![];
//                         let chunks = hashes.chunks(128);
//                         let total = chunks.len() - 1;
//                         for (i, chunk) in chunks.enumerate() {
//                             let mut outgoing_bytes = Vec::with_capacity(1024);
//                             for hash in chunk {
//                                 for byte in u64::to_be_bytes(*hash) {
//                                     outgoing_bytes.push(byte)
//                                 }
//                             }
//                             hash_bytes.push(
//                                 AppMessage::new(
//                                     content_id,
//                                     true,
//                                     i as u16,
//                                     total as u16,
//                                     Data::new(outgoing_bytes).unwrap(),
//                                 )
//                                 .to_cast(),
//                             )
//                         }
//                         eprintln!("duplicating hashes");
//                         hash_bytes.append(&mut hash_bytes.clone());
//                         eprintln!("spawning serve_broadcast_origin");
//                         _executor
//                             .spawn(serve_broadcast_origin(
//                                 broadcast_id,
//                                 Duration::from_millis(512),
//                                 bcast_send.clone(),
//                                 hash_bytes,
//                                 done_send.clone(),
//                             ))
//                             .detach();
//                         // sleep(sleep_time).await;
//                         Timer::after(sleep_time).await;
//                         let _done_res = done_recv.recv().await;
//                         eprintln!("Hashes sent: {}", _done_res.is_ok());
//                         // TODO
//                         // 9. SyncMessage::Transform a Link into Data

//                         //10. Send Data chunks via broadcast
//                         let mut c_data_vec = Vec::with_capacity(data_vec.len());
//                         let total_parts = total_parts - 1;
//                         for (i, data) in data_vec.into_iter().enumerate() {
//                             c_data_vec.push(
//                                 AppMessage::new(content_id, false, i as u16, total_parts, data)
//                                     .to_cast(),
//                             )
//                         }
//                         _executor
//                             .spawn(serve_broadcast_origin(
//                                 broadcast_id,
//                                 Duration::from_millis(512),
//                                 bcast_send.clone(),
//                                 c_data_vec,
//                                 done_send.clone(),
//                             ))
//                             .detach();
//                     }
//                 }
//             }
//
async fn request_content_from_any_neighbor(
    cid: u16,
    hashes: bool,
    // first_page: bool,
    all_pages: bool,
    exclude: Option<GnomeId>,
    to_gnome_sender: ASender<ToGnome>,
) {
    eprintln!(
        "Sending a request for CID-{} (hashes: {}, all_pages: {})",
        cid, hashes, all_pages
    );
    let mut sync_requests: Vec<SyncRequest> = vec![];
    if hashes {
        sync_requests.push(SyncRequest::Hashes(cid, vec![]));
    }
    // if first_page {
    //     sync_requests.push(SyncRequest::AllFirstPages(Some(vec![cid])));
    // }
    if all_pages {
        sync_requests.push(SyncRequest::AllPages(vec![cid]));
    }
    let _ = to_gnome_sender
        .send(ToGnome::AskData(
            GnomeId::any(),
            exclude,
            NeighborRequest::Custom(
                SYNC_REQUEST,
                CastData::new(serialize_requests(sync_requests)).unwrap(),
            ),
        ))
        .await;
}
async fn serve_unicast(c_id: CastID, sleep_time: Duration, user_res: AReceiver<CastData>) {
    eprintln!("Serving unicast {:?}", c_id);
    loop {
        let recv_res = user_res.try_recv();
        if let Ok(data) = recv_res {
            eprintln!("U{:?}: {}", c_id, data);
        }
        // sleep(sleep_time).await;
        Timer::after(sleep_time).await;
    }
}
async fn serve_broadcast_origin(
    c_id: CastID,
    sleep_time: Duration,
    user_res: ASender<CastData>,
    data_vec: Vec<CastData>,
    done: ASender<()>,
) {
    eprintln!("Originating broadcast {:?}", c_id);
    // sleep(Duration::from_secs(2)).await;
    Timer::after(Duration::from_secs(2)).await;
    eprintln!("Initial sleep is over");
    // TODO: indexing
    for (i, data) in data_vec.into_iter().enumerate() {
        let send_res = user_res.send(data).await;
        if send_res.is_ok() {
            print!("BCed: {}\t", i + 1);
        } else {
            eprintln!(
                "Error while trying to broadcast: {:?}",
                send_res.err().unwrap()
            );
            break;
        }
        // println!("About to go to sleep for: {:?}", sleep_time);
        // sleep(sleep_time).await;
        Timer::after(sleep_time).await;
    }
    let _ = done.send(()).await;
}

// async fn serve_broadcast(
//     c_id: CastID,
//     sleep_time: Duration,
//     cast_data_recv: AReceiver<CastData>,
//     to_app_data_send: ASender<ToAppData>,
// ) {
//     eprintln!("Serving broadcast {:?}", c_id);
//     loop {
//         let recv_res = cast_data_recv.try_recv();
//         if let Ok(data) = recv_res {
//             eprintln!("B{:?}: {}", c_id, data);
//             let _ = to_app_data_send
//                 .send(ToAppData::BCastData(c_id, data))
//                 .await;
//         }
//         // sleep(sleep_time).await;
//         Timer::after(sleep_time).await;
//     }
// }
// async fn serve_multicast(
//     c_id: CastID,
//     sleep_time: Duration,
//     cast_data_recv: AReceiver<CastData>,
//     to_app_data_send: ASender<ToAppData>,
// ) {
//     eprintln!("Serving multicast {:?}", c_id);
//     loop {
//         let recv_res = cast_data_recv.try_recv();
//         if let Ok(data) = recv_res {
//             eprintln!("M{:?}: {}", c_id, data);
//             let _ = to_app_data_send
//                 .send(ToAppData::MCastData(c_id, data))
//                 .await;
//         }
//         // sleep(sleep_time).await;
//         Timer::after(sleep_time).await;
//     }
// }

async fn serve_unicast_origin(c_id: CastID, sleep_time: Duration, user_res: ASender<CastData>) {
    eprintln!("Originating unicast {:?}", c_id);
    let mut i: u8 = 0;
    loop {
        let send_res = user_res.send(CastData::new(vec![i]).unwrap()).await;
        if send_res.is_ok() {
            eprintln!("Unicasted {}", i);
        } else {
            eprintln!(
                "Error while trying to unicast: {:?}",
                send_res.err().unwrap()
            );
        }
        i = i.wrapping_add(1);

        // sleep(sleep_time).await;
        Timer::after(sleep_time).await;
    }
}

#[derive(Debug)]
struct AppMessage {
    pub is_hash: bool,
    pub content_id: ContentID,
    // pub d_type: DataType,
    pub part_no: u16,
    pub total_parts: u16,
    pub data: Data,
}

impl AppMessage {
    pub fn new(
        content_id: ContentID,
        is_hash: bool,
        part_no: u16,
        total_parts: u16,
        data: Data,
    ) -> Self {
        AppMessage {
            is_hash,
            content_id,
            part_no,
            total_parts,
            data,
        }
    }

    pub fn to_sync(self) -> SyncData {
        SyncData::new(self.bytes(0)).unwrap()
    }

    pub fn to_cast(self) -> CastData {
        CastData::new(self.bytes(0)).unwrap()
    }

    fn bytes(self, header_byte: u8) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(7 + self.data.len());
        bytes.push(header_byte);
        if self.is_hash {
            bytes.push(255);
        } else {
            bytes.push(0);
        }
        for byte in self.content_id.to_be_bytes() {
            bytes.push(byte);
        }
        for byte in self.part_no.to_be_bytes() {
            bytes.push(byte);
        }
        for byte in self.total_parts.to_be_bytes() {
            bytes.push(byte);
        }
        bytes.append(&mut self.data.bytes());
        bytes
    }
}

fn parse_cast(cast_data: CastData) -> Result<AppMessage, CastData> {
    // println!("Parse cast: {:?}", cast_data);
    let first = cast_data.first_byte();
    match first {
        Some(0) => {
            let mut bytes_iter = cast_data.bytes().into_iter();
            let is_hash = match bytes_iter.next() {
                Some(0) => false,
                Some(255) => true,
                _other => {
                    eprintln!("Error while parsing CastData: expected 0 or 255, got: {_other:?}");
                    return Err(CastData::empty());
                }
            };
            let b1 = bytes_iter.next().unwrap();
            let b2 = bytes_iter.next().unwrap();
            let content_id: ContentID = u16::from_be_bytes([b1, b2]);
            // println!("Decoded content ID: {}", content_id);
            let b1 = bytes_iter.next().unwrap();
            let b2 = bytes_iter.next().unwrap();
            let part_no: u16 = u16::from_be_bytes([b1, b2]);
            let b1 = bytes_iter.next().unwrap();
            let b2 = bytes_iter.next().unwrap();
            let total_parts: u16 = u16::from_be_bytes([b1, b2]);
            let data: Data = Data::new(bytes_iter.collect()).unwrap();
            Ok(AppMessage::new(
                content_id,
                is_hash,
                part_no,
                total_parts,
                data,
            ))
        }
        Some(_other) => Err(cast_data),
        None => Err(cast_data),
    }
}
// TODO: implement various fixed size heaps in order to preserve memory
// they should work as a FIFO queue in order not to disturb App's functioning.
//
struct HeapSmall {
    size: usize,
    start: usize,
    end: usize,
    the_heap: [(AppDefinedMsg, GnomeId); 16],
}
impl HeapSmall {
    pub fn new(prev_heap_opt: Option<Heap>) -> Self {
        let mut heap = HeapSmall {
            size: 0,
            start: 0,
            end: 0,
            the_heap: array::from_fn(|_i| {
                (
                    AppDefinedMsg {
                        m_type: 0,
                        c_id: 0,
                        d_id: 0,
                        data: Data::empty(0),
                    },
                    GnomeId::any(),
                )
            }),
        };
        if let Some(mut p_heap) = prev_heap_opt {
            while let Some((item, signed_by)) = p_heap.pop() {
                heap.push(item, signed_by);
            }
        }
        heap
    }

    pub fn push(&mut self, item: AppDefinedMsg, signed_by: GnomeId) {
        if self.size >= 16 {
            eprintln!("OVERWRITING HEAP!({})", self.size);
        }
        self.the_heap[self.end] = (item, signed_by);
        self.update_after_push();
    }

    pub fn peek(&self) -> Option<(AppDefinedMsg, GnomeId)> {
        if self.size == 0 {
            None
        } else {
            Some(self.the_heap[self.start].clone())
        }
    }

    pub fn pop(&mut self) -> Option<(AppDefinedMsg, GnomeId)> {
        let res = if self.size == 0 {
            None
        } else {
            Some(self.the_heap[self.start].clone())
        };
        if res.is_some() {
            self.update_after_pop();
        }
        res
    }

    pub fn len(&self) -> usize {
        self.size
    }

    pub fn reset(&mut self) {
        self.size = 0;
        self.start = 0;
        self.end = 0;
        self.the_heap = array::from_fn(|_i| {
            (
                AppDefinedMsg {
                    m_type: 0,
                    c_id: 0,
                    d_id: 0,
                    data: Data::empty(0),
                },
                GnomeId::any(),
            )
        });
    }

    fn update_after_push(&mut self) {
        // We are maxxed out, heap is eating it's own tail
        if self.size >= 16 {
            self.end = self.start;
            let mut new_start = self.start + 1;
            if new_start >= 16 {
                new_start = 0;
            }
            self.start = new_start;
        } else {
            self.size = self.size + 1;
            let mut new_end = self.end + 1;
            if new_end >= 16 {
                new_end = 0;
            }
            self.end = new_end;
        }
    }

    fn update_after_pop(&mut self) {
        self.size = self.size - 1;
        let mut new_start = self.start + 1;
        if new_start >= 16 {
            new_start = 0;
        }
        self.start = new_start;
    }
}

enum Heap {
    Void,
    Small(HeapSmall),
    // Medium, // 256 elements
    // Large,  // u16::MAX elems
}

impl Heap {
    pub fn push(&mut self, item: AppDefinedMsg, signed_by: GnomeId) {
        match self {
            Self::Small(hs) => {
                hs.push(item, signed_by);
            }
            _o => {
                // do nothing
            }
        }
    }
    pub fn peek(&self) -> Option<(AppDefinedMsg, GnomeId)> {
        match self {
            Self::Small(hs) => hs.peek(),
            _o => None,
        }
    }
    pub fn pop(&mut self) -> Option<(AppDefinedMsg, GnomeId)> {
        match self {
            Self::Small(hs) => hs.pop(),
            _o => None,
        }
    }
    pub fn len(&self) -> usize {
        match self {
            Self::Small(hs) => hs.len(),
            _o => 0,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn reset(&mut self) {
        match self {
            Self::Small(hs) => hs.reset(),
            _o => {
                // do nothing
            }
        }
    }
}
pub struct ShelfData {
    // A place to store ContentTrees (hollow as well as filled),
    // those get build from ChopData that comes from BCast by default
    // TODO: there can be multiple scenarios with LeafHashes, LeafData
    // and AppendMultipleContents arriving in different order.
    // We should be able to handle all of them.
    // If a hollow CTree gets transfered to DataStore,
    // we clone it, and add a pointer to which ContentID it was transferred.
    // Now when LeafData arrives we fill shelved CTree. When that tree is
    // filled we move it to Datastore.
    // When SyncMessage::AppendMultipleContents comes, shelf stores
    // a mapping of root_hash -> CID, so that when we have built CTree
    // we know where to put it, filled or hollow (we might decide not to
    // fill that content with Page data just yet).
    // ShelfData is in memory only, so it is not preserved when application is terminated.
    pub mapping: HashMap<u64, (Option<ContentID>, ContentTree, u16)>,

    // When LeafData arrives it searches for CTree using lookup HMap.
    // Then it asks for first Leaf/Page hash and compares it against it's Data hash,
    // if they match, following Data blocks go into this CTree.
    // If no CTree matches, entire Vector goes into waiting.
    // Once lookup table is extended with a new pointer, waiting list is being
    // scanned in search for a match.
    pub lookup: HashMap<(u8, u8), Vec<(u64, u64)>>,
    pub waiting: HashMap<u64, Vec<ChopData>>,
}
impl ShelfData {
    pub fn new() -> Self {
        ShelfData {
            mapping: HashMap::new(),
            lookup: HashMap::new(),
            waiting: HashMap::new(),
        }
    }
    pub fn empty_cid_added(&mut self, cid: u16, root_hash: u64) -> Option<ContentTree> {
        eprintln!("Updating shelf {} - {}", cid, root_hash);
        for (key, (co, c_tree, pg_missing)) in self.mapping.iter() {
            eprintln!(
                "on shelf: {} - {:?} {} missing {}",
                key,
                co,
                c_tree.len(),
                pg_missing
            );
        }
        // self.waiting
        if self.mapping.contains_key(&root_hash) {
            eprintln!("Mapping has key!");
            // TODO: return CTree
            let (_cid_o, c_tree, pg_missing) = self.mapping.remove(&root_hash).unwrap();
            // if pg_missing > 0 {
            //     eprintln!(
            //         "Still not filled {} from BCast, keeping on shelf",
            //         pg_missing
            //     );
            let _ = self
                .mapping
                .insert(root_hash, (Some(cid), c_tree, pg_missing));
            // }
            // return Some(c_tree);
        } else {
            eprintln!("Adding new key to mapping");
            let _ = self.mapping.insert(
                root_hash,
                (Some(cid), ContentTree::Empty(root_hash), u16::MAX),
            );
            // return None;
        }

        None
    }
    pub fn store(&mut self, mut data: Vec<ChopData>) -> Option<(ContentID, ContentTree)> {
        // we assume chops come in order & belong to the same resulting CTree
        // TODO: add support for chops that come out of order and/or are mixed types
        if data.is_empty() {
            eprintln!("in store, but empty data");
            return None;
        }
        let first = data.remove(0);
        if first.is_hashes() {
            let mut return_val = None;
            eprintln!("in store, hashes");
            //TODO
            let (f_ch_nr, f_ch_ct, f_cnt_nr, f_cnt_ct, f_pg_nr, f_pg_ct, f_data) =
                first.unpack_hashes().unwrap();
            let mut hbts = f_data.bytes();
            let b0 = hbts.remove(0);
            let b1 = hbts.remove(0);
            let b2 = hbts.remove(0);
            let b3 = hbts.remove(0);
            let b4 = hbts.remove(0);
            let b5 = hbts.remove(0);
            let b6 = hbts.remove(0);
            let b7 = hbts.remove(0);

            let f_hash = u64::from_be_bytes([b0, b1, b2, b3, b4, b5, b6, b7]);
            if f_pg_nr == 0 && data.len() as u16 >= f_pg_ct {
                let mut pg_idx = 1;
                let mut c_tree = ContentTree::Filled(Data::empty(f_hash));

                while !hbts.is_empty() {
                    let b0 = hbts.remove(0);
                    let b1 = hbts.remove(0);
                    let b2 = hbts.remove(0);
                    let b3 = hbts.remove(0);
                    let b4 = hbts.remove(0);
                    let b5 = hbts.remove(0);
                    let b6 = hbts.remove(0);
                    let b7 = hbts.remove(0);

                    let p_hash = u64::from_be_bytes([b0, b1, b2, b3, b4, b5, b6, b7]);
                    let _ = c_tree.append(Data::empty(p_hash));
                }
                while !data.is_empty() {
                    let hs_data = data.remove(0);
                    let (ch_nr, ch_ct, cnt_nr, cnt_ct, pg_nr, pg_ct, h_data) =
                        hs_data.unpack_hashes().unwrap();
                    if ch_nr == f_ch_nr
                        && ch_ct == f_ch_ct
                        && cnt_nr == f_cnt_nr
                        && cnt_ct == f_cnt_ct
                        && pg_ct == f_pg_ct
                        && pg_nr == f_pg_nr + pg_idx
                    {
                        let mut hbts = h_data.bytes();
                        while !hbts.is_empty() {
                            let b0 = hbts.remove(0);
                            let b1 = hbts.remove(0);
                            let b2 = hbts.remove(0);
                            let b3 = hbts.remove(0);
                            let b4 = hbts.remove(0);
                            let b5 = hbts.remove(0);
                            let b6 = hbts.remove(0);
                            let b7 = hbts.remove(0);

                            let p_hash = u64::from_be_bytes([b0, b1, b2, b3, b4, b5, b6, b7]);
                            let _ = c_tree.append(Data::empty(p_hash));
                        }
                    }
                    if pg_nr == pg_ct && data.is_empty() {
                        eprintln!("We are done with those chops");
                    }
                    pg_idx += 1;
                }
                let ct_hash = c_tree.hash();
                let fst_hash = c_tree.get_data_hash(0).unwrap();
                if let Some(d_vec) = self.lookup.get_mut(&(f_ch_nr, f_cnt_nr)) {
                    d_vec.push((ct_hash, fst_hash));
                } else {
                    self.lookup
                        .insert((f_ch_nr, f_cnt_nr), vec![(ct_hash, fst_hash)]);
                }
                // data in it
                let removed = self.mapping.remove(&ct_hash);
                let ct_len = c_tree.len();
                if let Some((cid_opt, _ex_ct, pg_missing)) = removed {
                    // TODO: make sure we do not overwrite CTree with partial
                    // if ex_ct.is_empty() {
                    if let Some(cid) = cid_opt {
                        if pg_missing >= c_tree.len() {
                            // we already have this Content in Datastore
                            return_val = Some((cid, c_tree.clone()));
                        } else {
                            return_val = Some((cid, _ex_ct.clone()));
                        }
                        // } else {
                        //     kk
                    }
                    self.mapping.insert(ct_hash, (cid_opt, c_tree, ct_len));
                    // return return_val;
                } else {
                    self.mapping.insert(ct_hash, (None, c_tree, ct_len));
                }
                if let Some(chop_data) = self.waiting.remove(&fst_hash) {
                    return self.store(chop_data);
                }
                //TODO
                // for _i in 0..self.waiting.len() {
                //     let chops = self.waiting.remove(0);
                //     let res = self.store(chops);
                //     if let Some((r_cid, r_ctree)) = res {
                //         if r_cid == cid {
                //             eprintln!("Pulled from waiting!");
                //             return Some(r_ctree);
                //         } else {
                //             eprintln!("add logic here");
                //             //TODO: insert back given tree
                //         }
                //     }
                // }
            } else {
                // TODO: we need to reorder these chops somehow
                hbts.insert(0, b7);
                hbts.insert(0, b6);
                hbts.insert(0, b5);
                hbts.insert(0, b4);
                hbts.insert(0, b3);
                hbts.insert(0, b2);
                hbts.insert(0, b1);
                hbts.insert(0, b0);
                eprintln!("TODO: Inserting out of order/incomplete LeafHashes");
                data.insert(
                    0,
                    ChopData::LeafHashes {
                        chop_nr: f_ch_nr,
                        chop_count: f_ch_ct,
                        content_nr: f_cnt_nr,
                        content_count: f_cnt_ct,
                        page_nr: f_pg_nr,
                        page_count: f_pg_ct,
                        data: Data::new(hbts).unwrap(),
                    },
                );
                // self.waiting.insert(f_hash, data);
                // return None;
            }
        } else if first.is_data() {
            eprintln!("in store, data {}", data.len() + 1);
            //TODO
            let (ch_nr, cnt_nr, pg_nr, f_data) = first.unpack_data().unwrap();
            let mut our_hash = 0;
            let f_hash = f_data.get_hash();
            eprintln!("searching for: ({},{}) {}", ch_nr, cnt_nr, f_hash);
            for (k, v) in self.lookup.iter() {
                eprintln!("Lookup {:?}: {:?}", k, v);
            }
            if let Some(p_vec) = self.lookup.get(&(ch_nr, cnt_nr)) {
                for (ct_hash, fst_hash) in p_vec {
                    if *fst_hash == f_hash {
                        our_hash = *ct_hash;
                        eprintln!("found it!");
                        break;
                    }
                }
            } else {
                eprintln!("unable to find!");
                data.insert(
                    0,
                    ChopData::LeafData {
                        chop_nr: ch_nr,
                        content_nr: cnt_nr,
                        page_nr: pg_nr,
                        data: f_data,
                    },
                );
                self.waiting.insert(f_hash, data);
                return None;
            }
            if our_hash == 0 {
                eprintln!("not found: hash 0");
                data.insert(
                    0,
                    ChopData::LeafData {
                        chop_nr: ch_nr,
                        content_nr: cnt_nr,
                        page_nr: pg_nr,
                        data: f_data,
                    },
                );
                self.waiting.insert(f_hash, data);
                return None;
            }
            //TODO: here we insert
            let (cid_opt, c_tree, pg_missing) = self.mapping.get_mut(&our_hash).unwrap();
            let f_hsh = c_tree.get_data_hash(0).unwrap();
            if f_hsh == f_hash {
                if let Ok(old_p) = c_tree.replace(0, f_data) {
                    if old_p.is_empty() {
                        *pg_missing -= 1;
                    }
                }
            } else {
                eprintln!("PG0  New hash: {} != {} old one", f_hash, f_hsh);
            }
            eprintln!("{:?} Tree len: {}", cid_opt, c_tree.len());
            while !data.is_empty() {
                // We can pop data, since it is indexed anyway
                let cp_data = data.pop().unwrap();
                let (_ch_nr, _cnt_nr, pg_nr, p_data) = cp_data.unpack_data().unwrap();
                if let Ok(e_hsh) = c_tree.get_data_hash(pg_nr) {
                    let new_hash = p_data.get_hash();
                    if e_hsh == new_hash {
                        if let Ok(old_p) = c_tree.replace(pg_nr, p_data) {
                            if old_p.is_empty() {
                                *pg_missing -= 1;
                                if *pg_missing % 1024 == 0 {
                                    eprintln!("still missing: {}", pg_missing);
                                }
                            }
                        }
                    } else {
                        eprintln!("PG#:{}   New hash: {} != {} old one", pg_nr, f_hash, f_hsh);
                    }
                } else {
                    eprintln!(
                        "ERROR: unable to get pg hash: {}, ctree len: {}",
                        pg_nr,
                        c_tree.len()
                    );
                }
            }
            if cid_opt.is_some() {
                if *pg_missing == 0 {
                    let (co, ct, _ct_len) = self.mapping.remove(&our_hash).unwrap();
                    // TODO: remove from lookup
                    if let Some(mut p_vec) = self.lookup.remove(&(ch_nr, cnt_nr)) {
                        for _i in 0..p_vec.len() {
                            let (rh, fh) = p_vec.remove(0);
                            if rh == our_hash {
                                eprintln!("dropped from lookup");
                                break;
                            }
                            p_vec.push((fh, rh));
                        }
                    } else {
                        eprintln!("Lookup search failed");
                    }
                    let c = co.unwrap();
                    return Some((c, ct));
                } else {
                    eprintln!("But still {} PG missing", pg_missing);
                }
            }
        } else {
            // TODO: new ChopData type!
        }
        eprintln!("ShelfData store is done.");
        None
        // Some((1, ContentTree::Empty(0)))
    }
}
pub struct ApplicationData {
    storage: PathBuf,
    autosave: bool,
    policy: (StoragePolicy, Vec<u16>),
    change_reg: ChangeRegistry,
    contents: Datastore,
    hash_to_temp_idx: HashMap<u64, u16>,
    partial_data: HashMap<u16, (Vec<u64>, HashMap<u64, Data>)>,
    shelf: ShelfData,
    disk_root_hash: u64,
    heap_auto_forward: bool,
    heap: Heap,
}
// HEAP is an additional way for Apps to extend their logic above the limits of
// Policy–Requirements–Capabilities–ByteSets offering. Latter support simple CRUD+
// operations.
//
// For example if a user wants to edit his Forum Post but has no Capability to do so,
// a machanism can be defined for the user to post a UserDefined SyncMessage asking for this
// change. It then gets pushed onto the heap.
// Once a Moderator comes he can pop/peek from that heap to check user's request validity.
// If valid Moderator goes to submit a reqular SyncMessage that will modify selected Content.
//
// Apps can be defined that run on heap only, so that they persist only in memory.
//
// There could be a mechanism for writing heap history to disk.
// If there comes to a situation where a Swarm gets forked into two independent
// network instances a heap history might be used to (automatically) merge those two together.
//
// Heap management – it's your job!
// App can pop data from it's local heap and then this local heap is different from other
// heaps in this swarm.
// But this is fine – it is Apps responsibility to handle the heap!
// If something needs to be synced across the Swarm then a reqular SyncMessage
// has to be sent up, like in above example.
// If an App has some in–memory data structures that are not based on Datastore then
// this needs App level logic to handle syncing on it's own.
//

impl ApplicationData {
    pub async fn unload_from_memory(
        &mut self,
        // storage: &PathBuf,
        // policy: &StoragePolicy,
        to_purge_count: usize,
        mut usage: Vec<(u16, usize)>,
    ) -> usize {
        // CIDs that were not recently used should be moved out
        // of memory first, later those least recently used and so on.
        let mut unloaded_so_far = 0;
        let recently_used = self.registry();
        let mut unload_candidates: Vec<(u16, usize)> = usage
            .clone()
            .into_iter()
            .filter(|&(c_id, _mem)| !recently_used.contains(&c_id))
            .collect();
        if unload_candidates.is_empty() {
            return unloaded_so_far;
        }

        while !unload_candidates.is_empty() {
            let (c_id, pages_used) = unload_candidates.remove(0);
            if pages_used > 0 {
                if let Ok(cloned_c) = self.clone_content(c_id) {
                    let p_use_before = cloned_c.used_memory_pages();
                    let cloned_shell = cloned_c.shell();
                    let p_use_after = cloned_shell.used_memory_pages();
                    if p_use_before - p_use_after > 0 {
                        let _ = self.update(c_id, cloned_shell);
                        unloaded_so_far = unloaded_so_far + p_use_before - p_use_after;
                        if unloaded_so_far >= to_purge_count {
                            break;
                        }
                    }
                    self.save_content_to_disk(c_id, Some(cloned_c)).await;
                }
            }
        }

        if unloaded_so_far < to_purge_count {
            eprintln!("We should do a better cleanup");
            while !usage.is_empty() {
                let (c_id, _p_used) = usage.remove(0);
                if let Ok((d_type, r_hash)) = self.content_root_hash(c_id) {
                    if d_type.is_link() {
                        continue;
                    }
                    let p_use_before = self.contents.used_memory_pages_for(c_id);
                    let c_empty = Content::Data(d_type, 1, ContentTree::Empty(r_hash));
                    let _ = self.contents.update(c_id, c_empty);
                    unloaded_so_far = unloaded_so_far + p_use_before - 1;
                    if unloaded_so_far >= to_purge_count {
                        break;
                    }
                    yield_now().await;
                }
            }
        }
        unloaded_so_far
    }
    async fn save_content_to_disk(
        &mut self,
        // policy: &StoragePolicy,
        // storage: &Path,
        c_id: ContentID,
        content: Option<Content>,
    ) {
        eprintln!("save_content_to_disk: {:?}", self.storage);
        // TODO: respect storage policy
        let (should_store, max_page) = should_store_content_on_disk(&self.policy, c_id);
        if should_store {
            let content = if let Some(cnt) = content {
                cnt
            } else {
                self.clone_content(c_id).unwrap()
            };
            eprintln!("Writing {c_id} to {:?}…", self.storage);
            let write_fresh_file = false;
            if let Some(first_page) =
                store_content_on_disk(c_id, &self.storage, &content, max_page, write_fresh_file)
                    .await
            {
                store_first_pages_on_disk(vec![(c_id, first_page)], &self.storage).await;
            }
            let d_store = self.storage.join("datastore.sync");
            eprintln!("Updating {:?}…", d_store);
            write_datastore_to_disk(d_store, &self).await;
        } else {
            eprintln!("Not writing {c_id} to disk");
        }
    }

    pub fn new(
        app_type: Option<AppType>,
        storage: PathBuf,
        autosave: bool,
        policy: (StoragePolicy, Vec<ContentID>),
        heap_auto_forward: bool,
    ) -> Self {
        let contents = if let Some(at) = &app_type {
            Datastore::new(*at)
        } else {
            Datastore::empty()
        };
        eprintln!("ApplicationData::new(storage: {storage:?})");
        ApplicationData {
            storage,
            autosave,
            policy,
            change_reg: ChangeRegistry::new(),
            contents,
            hash_to_temp_idx: HashMap::new(),
            partial_data: HashMap::new(),
            shelf: ShelfData::new(),
            disk_root_hash: 0,
            heap_auto_forward,
            heap: Heap::Small(HeapSmall::new(None)),
        }
    }
    pub fn empty(
        storage: PathBuf,
        autosave: bool,
        policy: (StoragePolicy, Vec<ContentID>),
        heap_auto_forward: bool,
    ) -> Self {
        eprintln!("ApplicationData::empty(storage: {storage:?})");
        ApplicationData {
            storage,
            autosave,
            policy,
            change_reg: ChangeRegistry::new(),
            contents: Datastore::empty(),
            hash_to_temp_idx: HashMap::new(),
            partial_data: HashMap::new(),
            shelf: ShelfData::new(),
            disk_root_hash: 0,
            heap_auto_forward,
            heap: Heap::Small(HeapSmall::new(None)),
        }
    }

    pub fn next_c_id(&self) -> Option<ContentID> {
        let next_id = self.contents.len();
        if next_id <= u16::MAX {
            Some(next_id)
        } else {
            None
        }
    }
    pub fn update_partial(&mut self, is_hash_data: bool, data: Data) {
        if is_hash_data {
            let mut next_idx = 0;
            for i in 0..=u16::MAX {
                if !self.partial_data.contains_key(&i) {
                    next_idx = i;
                    break;
                }
            }
            let total_parts = data.len() >> 3;
            let mut all_hashes = Vec::with_capacity(total_parts);
            let mut bytes = data.clone().bytes();
            all_hashes.push(0);
            for _i in 0..total_parts {
                let mut hash: [u8; 8] = [0; 8];
                for item in &mut hash {
                    *item = bytes.drain(0..1).next().unwrap();
                }
                let hash = u64::from_be_bytes(hash);
                // eprintln!("Expecting hash: {}", hash);
                all_hashes.push(hash);
                self.hash_to_temp_idx.insert(hash, next_idx);
            }
            let mut new_hm = HashMap::new();
            // eprintln!("Inserting data len: {}", data.len());
            new_hm.insert(0, data);
            self.partial_data.insert(next_idx, (all_hashes, new_hm));
        } else {
            let hash = data.get_hash();
            // eprintln!("Got hash: {}", hash);
            if let Some(temp_idx) = self.hash_to_temp_idx.get(&hash) {
                // println!("Oh yeah");
                if let Some((vec, mut hm)) = self.partial_data.remove(temp_idx) {
                    // eprintln!("Inserting data len: {}", data.len());
                    hm.insert(hash, data);
                    // println!("{} ==? {}", vec.len(), hm.len());
                    if vec.len() == hm.len() {
                        // eprintln!("two");
                        // Some(SyncMessage::from_data(vec, hm).unwrap())
                    } else {
                        self.partial_data.insert(*temp_idx, (vec, hm));
                        // None
                    }
                } else {
                    // None
                }
            } else {
                // None
            }
        }
    }
    // TODO: this needs rework as well as SyncMessage::from_data
    pub fn process(&mut self, data: SyncData) -> Option<SyncMessage> {
        let d_len = data.len();
        let d_hash = data.hash();
        eprintln!("processing data size: {}", d_len);
        let mut bytes = data.bytes();
        let m_type = SyncMessageType::new(&mut bytes);
        let mut drained_bytes = m_type.as_bytes();
        let part_no = bytes.drain(0..1).next().unwrap();
        let total_parts = bytes.drain(0..1).next().unwrap();
        drained_bytes.push(part_no);
        drained_bytes.push(total_parts);
        eprintln!(
            "Process SyncData {:?} [{}/{}] {} bytes",
            m_type, part_no, total_parts, d_len,
        );
        if part_no == 0 {
            if total_parts == 0 {
                let mut hm = HashMap::new();
                drained_bytes.append(&mut bytes);
                hm.insert(0, Data::new(drained_bytes).unwrap());
                // eprintln!("one");
                Some(SyncMessage::from_data(vec![0], hm).unwrap())
            } else {
                let mut next_idx = 0;
                for i in 0..=u16::MAX {
                    if !self.partial_data.contains_key(&i) {
                        // eprintln!("no key");
                        next_idx = i;
                        break;
                    }
                }
                let mut all_hashes = Vec::with_capacity((total_parts as usize) + 1);
                all_hashes.push(0);
                for _i in 0..total_parts {
                    let mut hash: [u8; 8] = [0; 8];
                    for item in &mut hash {
                        *item = bytes.drain(0..1).next().unwrap();
                        drained_bytes.push(*item);
                    }
                    eprintln!("Expecting hash: {:?}", hash);
                    let hash = u64::from_be_bytes(hash);
                    eprintln!("Expecting hash: {}", hash);
                    all_hashes.push(hash);
                    self.hash_to_temp_idx.insert(hash, next_idx);
                }
                let mut new_hm = HashMap::new();
                drained_bytes.append(&mut bytes);
                let data = Data::new(drained_bytes).unwrap();
                eprintln!("Inserting temp idx {} data len: {}", next_idx, data.len());
                new_hm.insert(0, data);
                self.partial_data.insert(next_idx, (all_hashes, new_hm));
                None
            }
        } else {
            // Second byte is non zero, so we received a non-head partial Data
            drained_bytes.append(&mut bytes);
            let data = Data::new(drained_bytes).unwrap();
            // let hash = data.get_hash();
            eprintln!("Got hash: {} (len: {}\n {})", d_hash, data.len(), data);
            if let Some(temp_idx) = self.hash_to_temp_idx.get(&d_hash) {
                eprintln!("tmp idx: {}", temp_idx);
                if let Some((vec, mut hm)) = self.partial_data.remove(temp_idx) {
                    eprintln!("Inserting data len: {}", data.len());
                    hm.insert(d_hash, data);
                    eprintln!("{} ==? {}", vec.len(), hm.len());
                    if vec.len() == hm.len() {
                        eprintln!("processing gave Some results");
                        Some(SyncMessage::from_data(vec, hm).unwrap())
                    } else {
                        eprintln!("processing insert partial data");
                        self.partial_data.insert(*temp_idx, (vec, hm));
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            }
        }
    }

    pub fn set_disk_hash(&mut self) {
        self.disk_root_hash = self.root_hash();
    }

    pub fn set_new_storage_policy(
        &mut self,
        s_storage: PathBuf,
        policy: StoragePolicy,
        cid_vec: Vec<ContentID>,
    ) {
        // eprintln!("old:{:?} new:{:?}", self.storage, s_storage);
        self.storage = s_storage;
        if policy.is_a_match_policy() && cid_vec.is_empty() {
            self.policy.0 = policy;
        } else {
            self.policy = (policy, cid_vec);
        }
    }
    fn root_hash(&self) -> u64 {
        self.contents.hash()
    }

    pub fn shell(&self, c_id: ContentID) -> Result<Content, AppError> {
        self.contents.shell(c_id)
    }
    pub fn clone_content(&mut self, c_id: ContentID) -> Result<Content, AppError> {
        self.change_reg.insert(c_id);
        self.contents.clone_content(c_id)
    }
    pub fn content_root_hash(&self, c_id: ContentID) -> Result<(DataType, u64), AppError> {
        let result = self.contents.get_root_content_typed_hash(c_id);
        if let Ok(value) = result {
            Ok(value)
        } else {
            Err(result.err().unwrap())
        }
    }
    pub fn registry(&self) -> Vec<ContentID> {
        self.change_reg.read()
    }

    pub fn all_content_typed_root_hashes(&self) -> Vec<Vec<(DataType, u64)>> {
        self.contents.all_typed_root_hashes()
    }
    pub fn transform_link(&mut self, content_id: ContentID) -> Result<Content, AppError> {
        self.change_reg.insert(content_id);
        let ti = self.contents.take_transform_info(content_id)?;
        let d_type = ti.d_type;
        let mem_size = ti.data.len() as u16;
        let c_tree = ti.into_tree();
        let new_content = Content::Data(d_type, mem_size, c_tree);
        self.contents.update(content_id, new_content)
    }
    pub fn update_transformative_link(
        &mut self,
        is_hash: bool,
        content_id: ContentID,
        part_no: u16,
        total_parts: u16,
        data: Data,
    ) -> Result<(DataType, Vec<u16>, Vec<u16>), AppError> {
        self.change_reg.insert(content_id);
        self.contents
            .update_transformative_link(is_hash, content_id, part_no, total_parts, data)
    }
    pub fn append(&mut self, content: Content) -> Result<u64, AppError> {
        let index_to_add = self.contents.len();
        if index_to_add == u16::MAX {
            return Err(AppError::DatastoreFull);
        }
        self.change_reg.insert(index_to_add);
        self.contents.append(content)
    }
    pub fn get_type_and_len(&self, c_id: ContentID) -> Result<(DataType, u16), AppError> {
        self.contents.type_and_len(c_id)
    }
    pub fn read_data(&self, c_id: ContentID, data_id: u16) -> Result<Data, AppError> {
        self.contents.read_data((c_id, data_id))
    }
    pub fn read_link_ti_data(
        &self,
        c_id: ContentID,
        data_id: u16,
        d_type: DataType,
    ) -> Result<(Data, u16), AppError> {
        // self.change_reg.insert(c_id);
        self.contents.read_link_data((c_id, data_id), d_type)
    }
    pub fn insert_data(&mut self, c_id: ContentID, d_id: u16, data: Data) -> Result<u64, AppError> {
        self.change_reg.insert(c_id);
        self.contents.insert_data(c_id, d_id, data)
    }
    pub fn append_data(&mut self, c_id: ContentID, data: Data) -> Result<u64, AppError> {
        self.change_reg.insert(c_id);
        self.contents.append_data(c_id, data)
    }
    pub fn pop_data(&mut self, c_id: ContentID) -> Result<Data, AppError> {
        self.change_reg.insert(c_id);
        self.contents.pop_data(c_id)
    }
    pub fn update_data(
        &mut self,
        c_id: ContentID,
        d_id: u16,
        data: Data,
    ) -> Result<Data, AppError> {
        self.change_reg.insert(c_id);
        // if self.app_type == AppType::Other(0) && c_id == 0 && d_id == 0 {
        //     eprintln!("Maybe we should update AppType?");
        // }
        self.contents.update_data((c_id, d_id), data)
    }
    pub fn remove_data(&mut self, c_id: ContentID, d_id: u16) -> Result<Data, AppError> {
        self.change_reg.insert(c_id);
        self.contents.remove_data(c_id, d_id)
    }
    pub fn update(&mut self, c_id: ContentID, content: Content) -> Result<Content, AppError> {
        self.change_reg.insert(c_id);
        self.contents.update(c_id, content)
    }
    pub fn get_all_data(&mut self, c_id: ContentID) -> Result<Vec<Data>, AppError> {
        self.change_reg.insert(c_id);
        let read_result = self.contents.read_data((c_id, 0));
        let mut data_vec = vec![];
        if let Ok(data) = read_result {
            data_vec.push(data);
        } else {
            return Err(read_result.err().unwrap());
        }
        for i in 1..u16::MAX {
            let read_result = self.contents.read_data((c_id, i));
            if let Ok(data) = read_result {
                data_vec.push(data);
            } else {
                break;
            }
        }
        // eprintln!("CID-{} has {} Data blocks", c_id, data_vec.len());
        Ok(data_vec)
    }
    pub fn get_data_range(
        &mut self,
        c_id: ContentID,
        page_from: u16,
        page_to_incl: u16,
    ) -> Result<Vec<Data>, AppError> {
        // eprintln!("get_data_range {} {}-{}", c_id, page_from, page_to_incl);
        // TODO: implement logic
        self.change_reg.insert(c_id);
        let mut data_vec = Vec::with_capacity(64);
        for i in page_from..=page_to_incl {
            let read_result = self.contents.read_data((c_id, i));
            if let Ok(data) = read_result {
                data_vec.push(data);
            } else {
                return Err(read_result.err().unwrap());
            }
        }
        // if data_vec.len() as u16 == page_to_excl - page_from {
        Ok(data_vec)
        // } else {
        //     Err(AppError::Smthg)
        // }
    }

    pub fn content_bottom_hashes(&self, c_id: ContentID) -> Result<Vec<u64>, AppError> {
        self.contents.content_bottom_hashes(c_id)
    }
    pub fn get_all_page_hashes(&self, c_id: ContentID) -> Result<Vec<Data>, AppError> {
        let hashes_vec = self.contents.content_bottom_hashes(c_id)?;
        // eprintln!("Got hashes vec");
        let mut results = vec![];
        let mut hash_iter = hashes_vec.into_iter();
        let mut i = 0;
        let mut bytes = Vec::with_capacity(1024);
        while let Some(hash) = hash_iter.next() {
            if i == 128 {
                i = 0;
                let ready_bytes = std::mem::replace(&mut bytes, Vec::with_capacity(1024));
                results.push(Data::new(ready_bytes).unwrap());
            }
            for byte in hash.to_be_bytes() {
                bytes.push(byte);
            }
            i += 1;
        }
        results.push(Data::new(bytes).unwrap());
        Ok(results)
    }

    pub fn get_all_transform_info_hashes(
        &self,
        c_id: ContentID,
        // d_type: DataType,
    ) -> Result<Vec<Data>, AppError> {
        self.contents.link_transform_info_hashes(c_id)
        // let hashes_vec = self.contents.link_transform_info_hashes(c_id,d_type)?;
        // println!("Got hashes vec");
        // let mut results = vec![];
        // let mut hash_iter = hashes_vec.into_iter();
        // let mut i = 0;
        // let mut bytes = Vec::with_capacity(1024);
        // while let Some(hash) = hash_iter.next() {
        //     if i == 128 {
        //         i = 0;
        //         let ready_bytes = std::mem::replace(&mut bytes, Vec::with_capacity(1024));
        //         results.push(Data::new(ready_bytes).unwrap());
        //     }
        //     for byte in hash.to_be_bytes() {
        //         bytes.push(byte);
        //     }
        //     i += 1;
        // }
        // results.push(Data::new(bytes).unwrap());
        // Ok(results)
    }

    pub fn get_partial_hashes(&self) -> Vec<Data> {
        let mut results = Vec::with_capacity(self.partial_data.len());
        for (_vec, pdata) in self.partial_data.values() {
            if let Some(hdata) = pdata.get(&0) {
                results.push(hdata.clone());
            }
        }
        results
    }
    pub fn get_partial_data(&self) -> Vec<Data> {
        let mut results = Vec::with_capacity(self.partial_data.len());
        for (_vec, pdata) in self.partial_data.values() {
            for (h, data) in pdata {
                if *h == 0 {
                    continue;
                } else {
                    results.push(data.clone());
                }
            }
        }
        results
    }

    pub async fn process_change_content(
        &mut self,
        c_id: ContentID,
        d_type: DataType,
        operation: ChangeContentOperation,
        requirements: SyncRequirements,
        data: Data,
        missing_pages: &mut (u16, HashMap<u64, usize>),
        swarm_id: SwarmID,
        to_app_mgr_send: ASender<ToAppMgr>,
    ) {
        match operation {
            ChangeContentOperation::DirectCTreeRebuild => {
                eprintln!("ChangeContent {} (chunks len: {})", c_id, data.len() >> 3);
                //TODO: we need to verify we actually can change content
                // this is possible only if existing and new d_types match
                // or if existing d_type is Link
                if !requirements.pre_validate(c_id, &self) {
                    eprintln!("PRE validation failed for ChangeContent(DirectCTreeRebuild )");
                    return;
                }
                //TODO: take 8-byte hashes from data and push Data::empty(hash)
                // to new Content
                // We need to inform AppMgr about how many pages are missing
                // (and possibly their ids and hashes)
                let old_missing_pages = std::mem::replace(missing_pages, (c_id, HashMap::new()));
                if !old_missing_pages.1.is_empty() {
                    eprintln!(
                        "Old ChangeContent procedure not complete! ({})",
                        old_missing_pages.1.len()
                    );
                }
                let bytes = data.bytes();
                let mut byte_groups_iter = bytes.chunks_exact(8);
                // let new_data_len = byte_groups_iter.len() as u16;
                let first_hash =
                    u64::from_be_bytes(byte_groups_iter.next().unwrap().try_into().unwrap());
                let mut new_hashes = vec![first_hash];
                missing_pages.1.insert(first_hash, 0);
                eprintln!("New content\n{}", first_hash);
                let mut new_content = Content::from(d_type, Data::empty(first_hash)).unwrap();
                // eprintln!("New content hash: {}", new_content.hash());
                let mut i = 1;
                while let Some(bytes_group) = byte_groups_iter.next() {
                    let hash = u64::from_be_bytes(bytes_group.try_into().unwrap());
                    eprintln!("push: {}", hash);
                    let _ = new_content.push_data(Data::empty(hash));
                    new_hashes.push(hash);
                    missing_pages.1.insert(hash, i);
                    i += 1;
                    // let d_hashes = new_content.data_hashes();
                    // for d_hash in d_hashes {
                    // eprintln!("NCDH: {:?}", d_hashes);
                    // }
                    // eprintln!("New content hash: {}", new_content.hash());
                }
                // let d_hashes = new_content.data_hashes();
                // for d_hash in d_hashes {
                // eprintln!("Final NCDH: {:?}", d_hashes);
                // }
                let res = self.update(c_id, new_content);
                if let Ok(mut old_content) = res {
                    if !requirements.post_validate(c_id, &self) {
                        let restore_res = self.update(c_id, old_content);
                        eprintln!("POST validation failed on ChangeContent");
                        eprintln!("Restore result: {:?}", restore_res);
                    } else {
                        //TODO: insert any old Data with same hash into new content
                        let mut old_data = HashMap::with_capacity(old_content.len() as usize);
                        let mut first_hash_old = 0;
                        while let Ok(data) = old_content.pop_data() {
                            first_hash_old = data.get_hash();
                            // eprintln!("old hash after pop: {}", old_content.hash());
                            old_data.insert(first_hash_old, data);
                        }
                        for (d_id, hash) in new_hashes.iter().enumerate() {
                            if let Some(data) = old_data.remove(&hash) {
                                eprintln!("Restoring Page {}-{} from existing data", c_id, d_id);
                                missing_pages.1.remove(hash);
                                let _ = self.update_data(c_id, d_id as u16, data);
                            }
                        }
                        let main_page_option = if first_hash_old == first_hash {
                            None
                        } else {
                            Some(Data::empty(first_hash))
                        };
                        if missing_pages.1.is_empty() {
                            let _to_mgr_res = to_app_mgr_send
                                .send(ToAppMgr::ContentChanged(
                                    swarm_id,
                                    c_id,
                                    d_type,
                                    main_page_option,
                                ))
                                .await;
                        }
                        let hash = self.root_hash();
                        // let _res = to_gnome_sender.send(ToGnome::UpdateAppRootHash(hash));
                        // Here we should NOT autosave, because we only change hashes!
                        // if self.autosave {
                        //     self.save_content_to_disk(c_id, None).await;
                        // }
                        eprintln!("ChangeContent completed successfully ({})", hash);
                    }
                } else {
                    eprintln!("Update procedure failed: {:?}", res);
                }
            }
            ChangeContentOperation::DropAndAppend(drop_count) => {
                if !requirements.pre_validate(c_id, &self) {
                    eprintln!("PRE validation failed for ChangeContent(DropAndAppend)");
                    return;
                }
                // TODO: procedure
                let clone_result = self.clone_content(c_id);
                if clone_result.is_err() {
                    eprintln!("Could not clone for DropAndAppend");
                    return;
                }
                let mut new_content = clone_result.unwrap();
                for _i in 0..drop_count {
                    let _ = new_content.pop_data();
                }
                let bytes = data.bytes();
                let byte_groups_iter = bytes.chunks_exact(8);
                for chunk in byte_groups_iter {
                    let hsh = u64::from_be_bytes(chunk.try_into().unwrap());
                    let _ = new_content.push_data(Data::empty(hsh));
                }
                let res = self.update(c_id, new_content);
                if let Ok(old_content) = res {
                    if !requirements.post_validate(c_id, &self) {
                        let restore_res = self.update(c_id, old_content);
                        eprintln!("POST validation failed on ChangeContent(DropAndAppend)");
                        eprintln!("Restore result: {:?}", restore_res);
                    } else {
                        if self.autosave {
                            self.save_content_to_disk(c_id, None).await;
                        }
                        eprintln!("ChangeContent(DropAndAppend) completed");
                    }
                } else {
                    eprintln!("Could not update content: {}", res.err().unwrap());
                }
            }
            ChangeContentOperation::PopAndAppendConverted(pop_count) => {
                eprintln!("PopAndAppendConverted to pop: {}", pop_count);
                if !requirements.pre_validate(c_id, &self) {
                    eprintln!("PRE validation failed for ChangeContent(PopAndAppendConverted)");
                    return;
                }
                // TODO: procedure
                let clone_result = self.clone_content(c_id);
                if clone_result.is_err() {
                    eprintln!("Could not clone for PopAndAppendConverted");
                    return;
                }
                let mut new_content = clone_result.unwrap();
                eprintln!("orig_hsh: {}", new_content.hash());
                eprintln!("bhs: {:?}", new_content.data_hashes());
                let mut popped_data = VecDeque::with_capacity(pop_count as usize);
                for _i in 0..pop_count {
                    popped_data.push_front(new_content.pop_data().unwrap());
                }
                eprintln!("orig_hsh2: {}", new_content.hash());
                eprintln!("bhs2: {:?}", new_content.data_hashes());
                while let Some(dta) = popped_data.pop_front() {
                    eprintln!("paac read0: {}", dta.get_hash());
                    for chunk in dta.bytes().chunks_exact(8) {
                        let shs = u64::from_be_bytes(chunk.try_into().unwrap());
                        eprintln!("paac read: {}", shs);
                        let _ = new_content.push_data(Data::empty(shs));
                    }
                }
                eprintln!("bhs read: {:?}", new_content.data_hashes());
                let res = self.update(c_id, new_content);
                if let Ok(old_content) = res {
                    if !requirements.post_validate(c_id, &self) {
                        let restore_res = self.update(c_id, old_content);
                        eprintln!("POST validation failed on ChangeContent(PopAndAppendConverted)");
                        eprintln!("Restore result: {:?}", restore_res);
                    } else {
                        if self.autosave {
                            self.save_content_to_disk(c_id, None).await;
                        }
                        eprintln!("ChangeContent(PopAndAppendConverted) completed");
                    }
                } else {
                    eprintln!("Could not update content: {}", res.err().unwrap());
                }
            }
            ChangeContentOperation::PopAndCTreeRebuild(pop_count) => {
                eprintln!("PopAndCTreeRebuild to pop: {}", pop_count);
                if !requirements.pre_validate(c_id, &self) {
                    eprintln!("PRE validation failed for ChangeContent(PopAndCTreeRebuild)");
                    return;
                }
                // TODO: procedure
                let clone_result = self.clone_content(c_id);
                if clone_result.is_err() {
                    eprintln!("Could not clone for PopAndCTreeRebuild");
                    return;
                }
                let mut cloned_content = clone_result.unwrap();
                let mut popped_data = VecDeque::with_capacity(pop_count as usize);
                for _i in 0..pop_count {
                    popped_data.push_front(cloned_content.pop_data().unwrap());
                }
                drop(cloned_content);
                let mut new_content = Content::from(d_type, Data::empty(0)).unwrap();
                while let Some(dta) = popped_data.pop_front() {
                    eprintln!("pactr read: {}(size: {})", dta.get_hash(), dta.len());
                    for chunk in dta.bytes().chunks_exact(8) {
                        let hsh = u64::from_be_bytes(chunk.try_into().unwrap());
                        eprintln!("pactr push: {}", hsh);
                        let _ = new_content.push_data(Data::empty(hsh));
                    }
                }
                eprintln!("Rnew_hash: {}", new_content.hash());
                eprintln!("Rbhs: {:?}", new_content.data_hashes());
                let res = self.update(c_id, new_content);
                if let Ok(old_content) = res {
                    if !requirements.post_validate(c_id, &self) {
                        let restore_res = self.update(c_id, old_content);
                        eprintln!("POST validation failed on ChangeContent(PopAndCTreeRebuild)");
                        eprintln!("Restore result: {:?}", restore_res);
                    } else {
                        // Here we do not need to autosave
                        // self.save_content_to_disk(c_id, None).await;
                        eprintln!("ChangeContent(PopAndCTreeRebuild) completed");
                        // let main_page = self.read_data(c_id, 0).unwrap();
                        let _to_mgr_res = to_app_mgr_send
                            .send(ToAppMgr::ContentChanged(
                                swarm_id, c_id, d_type, // Some(main_page),
                                None,
                            ))
                            .await;
                    }
                } else {
                    eprintln!("Could not update content: {}", res.err().unwrap());
                }
            }
        }
    } // TODO: design application level interface
      // fn update_app_type(&mut self) -> bool {
      //     if let Ok(mut manif_pages) = self.get_data_range(0, 0, 0) {
      //         let first_page = manif_pages.remove(0);
      //         if first_page.is_empty() {
      //             false
      //         } else {
      //             self.app_type = Some(AppType::from(first_page.first_byte()));
      //             true
      //         }
      //     } else {
      //         false
      //     }
      // }
      //

    pub fn set_heap_auto_forward(&mut self, new_setting: bool) {
        // TODO: implement a mechanism to gradually clean up heap
        eprintln!("heap_auto_forward set to: {}", new_setting);
        self.heap_auto_forward = new_setting;
    }

    pub fn should_auto_forward_heap_msg(&self) -> bool {
        self.heap_auto_forward && self.heap.is_empty()
    }

    // pushing comes from Swarm only
    fn push_heap(&mut self, app_msg: AppDefinedMsg, signed_by: GnomeId) {
        // eprintln!("Push Heap {header}[len:{}] (© {signed_by})", data.len());
        self.heap.push(app_msg, signed_by);
    }

    // TODO: allow App to retrieve this data
    pub fn pop_heap(&mut self) -> Option<(AppDefinedMsg, GnomeId)> {
        self.heap.pop()
    }

    pub fn peek_heap(&self) -> Option<(AppDefinedMsg, GnomeId)> {
        self.heap.peek()
    }

    pub fn heap_size(&self) -> usize {
        self.heap.len()
    }

    pub fn reset_heap(&mut self) {
        self.heap.reset();
    }
    // TODO: allow for changing heap size
    // TODO: allow for setting autoforwarding of heap contents to App
    // TODO: some more heap ops?

    pub fn store_chop_data(&mut self, d_vec: Vec<ChopData>) -> Option<(ContentID, ContentTree)> {
        // TODO: add logic here, store on shelf, not on partial_data
        //
        eprintln!("In store_chop_data");
        self.shelf.store(d_vec)
    }
}

fn get_root_hash(hashes: &Vec<u64>) -> u64 {
    let h_len = hashes.len();
    let mut sub_hashes = Vec::with_capacity((h_len >> 1 as usize) + 1);
    for i in 0..h_len >> 1 {
        sub_hashes.push(double_hash(hashes[2 * i], hashes[2 * i + 1]));
    }
    if h_len % 2 == 1 {
        sub_hashes.push(hashes[h_len - 1]);
    }
    if sub_hashes.len() == 1 {
        return sub_hashes[0];
    } else {
        get_root_hash(&sub_hashes)
    }
}
pub async fn start_a_timer(
    sender: ASender<ToAppMgr>,
    timeout_type: TimeoutType,
    timeout: Duration,
) {
    let sleep_interval = Duration::from_millis(250);
    let mut elapsed = Duration::new(0, 0);
    let mut send_response = true;
    while elapsed < timeout {
        // sleep(sleep_interval).await;
        Timer::after(sleep_interval).await;
        elapsed = elapsed + sleep_interval;
        let res = sender.send(ToAppMgr::NoOp).await;
        if res.is_err() {
            eprintln!("Abrupting timeout for {timeout_type:?}");
            send_response = false;
            break;
        }
    }
    if send_response {
        eprintln!("{:?} timeout for {:?} is over", timeout, timeout_type);
        let _ = sender.send(ToAppMgr::TimeoutOver(timeout_type)).await;
    } else {
        eprintln!(
            "Abruptly terminating timeout for {:?} is over",
            timeout_type
        );
    }
}
pub async fn start_cycling_timer(
    sender: ASender<ToAppMgr>,
    timeout_type: TimeoutType,
    timeout: Duration,
) {
    loop {
        let sleep_interval = Duration::from_millis(250);
        let mut elapsed = Duration::new(0, 0);
        // let mut send_response = true;
        while elapsed < timeout {
            // sleep(sleep_interval).await;
            Timer::after(sleep_interval).await;
            elapsed = elapsed + sleep_interval;
            let res = sender.send(ToAppMgr::NoOp).await;
            if res.is_err() {
                eprintln!("Abrupting cycling timeout for {timeout_type:?}");
                // send_response = false;
                break;
            }
        }

        eprintln!(
            "{:?} cycling timeout for {:?} is over",
            timeout, timeout_type
        );
        let res = sender
            .send(ToAppMgr::TimeoutOver(timeout_type.clone()))
            .await;
        if res.is_err() {
            eprintln!("Done with cycling timer for {timeout_type:?}");
            break;
        }
    }
}
async fn update_active_reads(
    active_reads: &mut HashMap<ContentID, ReadState>,
    c_id: &ContentID,
    page_no: u16,
    app_data_send: &ASender<ToAppData>,
) {
    // eprintln!("update_active_reads");
    if let Some(rs) = active_reads.get_mut(&c_id) {
        // eprintln!("Some rs");
        if !rs.page_arrived_is_done(page_no) {
            // eprintln!("sending data to user");
            //TODO: send data chunk to user
            // TODO: store chunk size for every instance
            let next_chunk = if page_no % 64 > 0 {
                1 + page_no >> 6
            } else {
                page_no >> 6
            };
            // eprintln!("ReadNextChunk 1");
            let _ = app_data_send
                .send(ToAppData::ReadNextChunk(rs.requestor, *c_id, next_chunk))
                .await;
        }
    }
}

// async fn sync_timeout(sender: ASender<ToAppData>) {
//     let timeout = Duration::from_secs(5);
//     sleep(timeout).await;
//     let _ = sender.send(ToAppData::TimeoutSyncCheck).await;
// }
async fn change_content_task(
    c_id: ContentID,
    d_type: DataType,
    data_vec: Vec<Data>,
    app_data: &mut ApplicationData,
    app_data_send: &ASender<ToAppData>,
    to_gnome_sender: &ASender<ToGnome>,
) {
    if let Ok((curr_d_type, curr_content_len)) = app_data.get_type_and_len(c_id) {
        // eprintln!(
        //     "{} type: {:?}, len: {}",
        //     c_id, curr_d_type, curr_content_len
        // );
        let curr_hash = app_data.content_root_hash(c_id).unwrap();
        if curr_d_type == DataType::Link && curr_content_len > 0 {
            // if let Ok(_hashes) = app_data.read_link_ti_data(c_id, 0, curr_d_type) {
            eprintln!("We can not change a link with TransformInfo");
            return;
            // }
        } else if curr_d_type != d_type {
            eprintln!("We can not change content to different DataType");
            return;
        }
        // Step #1: We take hashes of provided Data from data_vec
        // There can be up to 65536 of 8-byte hashes so those can fill
        // up to 512 of 1024-byte Data blocks.
        let data_count = data_vec.len();
        let mut bottom_hashes_as_data_blocks = Vec::with_capacity((data_count >> 7) + 1);
        let mut bottom_hashes = Vec::with_capacity(data_count);
        for data in &data_vec {
            bottom_hashes.push(data.get_hash());
        }
        // TODO: check if only a single Data block has changed
        let existing_hashes = app_data.content_bottom_hashes(c_id).unwrap();
        let ex_len = existing_hashes.len();
        if ex_len == data_count {
            let mut only_difference: Option<u16> = None;
            for i in 0..data_count {
                if bottom_hashes[i] != existing_hashes[i] {
                    if only_difference.is_some() {
                        only_difference = None;
                        break;
                    } else {
                        only_difference = Some(i as u16);
                    }
                }
            }
            if let Some(d_id) = only_difference {
                eprintln!("Transforming ChangeContent -> UpdateData");
                let _ = app_data_send
                    .send(ToAppData::UpdateData(
                        c_id,
                        d_id,
                        data_vec[d_id as usize].clone(),
                    ))
                    .await;
                return;
            }
        }
        // TODO: there can also be a case where a single data has been inserted
        // and all other data stays the same
        // TODO: there can also be a case where a single data has been removed
        // and all other data stays the same
        // eprintln!("bottom hashes: {:?}", bottom_hashes);
        // eprintln!("pre root hash: {}", get_root_hash(&bottom_hashes));
        let bottom_chunks = bottom_hashes.chunks_exact(128);
        let bottom_remainder = bottom_chunks.remainder();
        for chunk in bottom_chunks {
            let mut bytes = Vec::with_capacity(1024);
            for hash in chunk {
                for byte in hash.to_be_bytes() {
                    bytes.push(byte);
                }
            }
            bottom_hashes_as_data_blocks.push(Data::new(bytes).unwrap());
        }
        if !bottom_remainder.is_empty() {
            let mut bytes = Vec::with_capacity(1024);
            for hash in bottom_remainder {
                for byte in hash.to_be_bytes() {
                    bytes.push(byte);
                }
            }
            bottom_hashes_as_data_blocks.push(Data::new(bytes).unwrap());
        }

        // If data_count <= 128 we can immediately update entire Content,
        // by sending a SyncMessage with all the hashes of new Data.
        // So in this case we go directly to Step #4, skipping Steps #2 and #3.
        //
        //
        // Step #2: If data_count > 128 Data blocks we need to make second
        // round for taking hashes from resulting HashData blocks
        //  - now there can be up to 4 new HashHashData blocks.
        if data_count > 128 {
            let available_data_ids = u16::MAX - curr_content_len;
            let blocks_to_drop_count = if available_data_ids < data_count as u16 {
                data_count as u16 - available_data_ids

                // TODO: we need to create a flag in swarm sync
                // metadata, that will
                // mark given Content as being in a change process,
                // so that other actions on this CID are blocked
                // until this flag is off.
                //
            } else {
                0
            };
            let mut hash_hash_data = Vec::with_capacity(4);
            let mut hash_hash_data_hashes = Vec::with_capacity(4);
            // panic!("THIS IS NOT FULLY IMPLEMENTED!!!");
            let hash_hash_chunks = bottom_hashes_as_data_blocks.chunks_exact(128);
            let hash_hash_remainder = hash_hash_chunks.remainder();

            let mut add_d_id = curr_content_len - blocks_to_drop_count;
            for chunk in hash_hash_chunks {
                let mut bytes = Vec::with_capacity(1024);
                for data in chunk {
                    for byte in data.get_hash().to_be_bytes() {
                        bytes.push(byte);
                    }
                }
                let data = Data::new(bytes).unwrap();
                for byte in data.get_hash().to_be_bytes() {
                    hash_hash_data_hashes.push(byte);
                }
                hash_hash_data.push((data, add_d_id));
                add_d_id = add_d_id + 1;
            }
            if !hash_hash_remainder.is_empty() {
                let mut bytes = Vec::with_capacity(1024);
                for data in hash_hash_remainder {
                    for byte in data.get_hash().to_be_bytes() {
                        bytes.push(byte);
                    }
                }
                let data = Data::new(bytes).unwrap();
                for byte in data.get_hash().to_be_bytes() {
                    hash_hash_data_hashes.push(byte);
                }
                hash_hash_data.push((data, add_d_id));
            }
            //
            //
            // Step #3: If we needed two rounds to fit hashes into single SyncMessage the
            // procedure has to be more complicated.
            // There can be two scenarios that can happen here:
            // 1. We have enough data_ids available to hold all Data blocks from
            // first round of counting hashes (up to 512 new Data blocks);
            // 2. we do not have enough data_ids.
            let mut content_to_work_on = app_data.clone_content(c_id).unwrap();
            eprintln!("orig_hsh0 {}", content_to_work_on.hash());
            eprintln!("bhs0 {:?}", content_to_work_on.data_hashes());
            // To realize scenario #2 we need to know how many
            // Data blocks we need to free.
            // TODO: We also need to know how many
            // existing Data blocks
            // are not going to stay in refreshed Content.
            // If blocks-to-be-purged count is not enough
            // to make room for incoming blocks we will also
            // have to drop some of other blocks that will
            // have to be re-synced again in next step.
            //
            // Scenario 2:
            // Here we need to first make enough room for as many new Data blocks as needed
            // (changing Content's root hash) and then proceed with scenario 1.
            // This Data removal can be done in a brute-force way by just removing
            // last N Data blocks (first implementation),
            // or in a more sophisticated way removing selected data_ids starting from
            // data_ids with greatest value and moving down.
            // One SyncMessage is enough for both scenarios so second one is preffered.
            for _i in 0..blocks_to_drop_count {
                eprintln!("Dropping data...");
                let _ = content_to_work_on.pop_data();
            }
            let mut old_hash = curr_hash.1;
            let hhd_len = hash_hash_data.len() as u16;
            for (hhd, _d_id) in &hash_hash_data {
                let _ = content_to_work_on.push_data(Data::empty(hhd.get_hash()));
            }
            let mut new_hash = content_to_work_on.hash();
            eprintln!("New hash: {}", new_hash);
            eprintln!("bhs0 {:?}", content_to_work_on.data_hashes());
            let reqs = SyncRequirements {
                pre: vec![(c_id, old_hash)],
                post: vec![(c_id, new_hash)],
            };
            let msg = SyncMessage::new(
                SyncMessageType::ChangeContent(
                    c_id,
                    d_type,
                    message::ChangeContentOperation::DropAndAppend(blocks_to_drop_count),
                ),
                reqs,
                Data::new(hash_hash_data_hashes).unwrap(),
            );
            let parts = msg.into_parts();
            for part in parts {
                eprintln!("ToGnome::AddData(DropAndAppend)");
                let _ = to_gnome_sender.send(ToGnome::AddData(part)).await;
            }
            // now we have to send updates that do not change
            // hash of our Content
            for (hhd, d_id) in hash_hash_data {
                eprintln!("paac write0: {}", hhd.get_hash());
                let reqs = SyncRequirements {
                    pre: vec![(c_id, new_hash)],
                    post: vec![(c_id, new_hash)],
                };
                let msg = SyncMessage::new(SyncMessageType::UpdateData(c_id, d_id), reqs, hhd);
                let parts = msg.into_parts();
                for part in parts {
                    eprintln!("ToGnome::AddData (UpdateData)");
                    let _ = to_gnome_sender.send(ToGnome::AddData(part)).await;
                }
            }
            //
            // Scenario 1:
            // We send a SyncMessage requesting to append multiple Datas to current
            // CID with provided list of hashes - here we change root hash of
            // our Content.
            // Then we send multiple Updates with actual HashHashData corresponding
            // to hashes from AppendMultipleDatas SyncMessage.
            // Next we send one more SyncMessage that requests to
            // pop all recently appended HashHashDatas (there can only be up to 4 of those)
            // use their contents as HashData hashes and once again expand CID with as many
            // Data::empty(hash) as needed.
            // This action is a second change of Content root hash.

            // pop & append
            old_hash = new_hash;
            // eprintln!("bhsw {:?}", content_to_work_on.data_hashes());
            for _i in 0..hhd_len {
                let pop_res = content_to_work_on.pop_data();
                if let Ok(_dta) = pop_res {
                    // eprintln!("paac prep pop: {}", dta.get_hash());
                } else {
                    // eprintln!("error poping data: {}", pop_res.err().unwrap());
                }
            }
            // eprintln!("bhsx {:?}", content_to_work_on.data_hashes());
            for blk in &bottom_hashes_as_data_blocks {
                eprintln!("paac write: {}", blk.get_hash());
                let _ = content_to_work_on.push_data(Data::empty(blk.get_hash()));
            }
            let bh_db_len = bottom_hashes_as_data_blocks.len() as u16;

            new_hash = content_to_work_on.hash();
            // eprintln!("new_hash: {}", new_hash);
            // eprintln!("bhs: {:?}", content_to_work_on.data_hashes());
            let reqs = SyncRequirements {
                pre: vec![(c_id, old_hash)],
                post: vec![(c_id, new_hash)],
            };
            let msg = SyncMessage::new(
                SyncMessageType::ChangeContent(
                    c_id,
                    d_type,
                    message::ChangeContentOperation::PopAndAppendConverted(hhd_len),
                ),
                reqs,
                Data::empty(0),
            );
            let parts = msg.into_parts();
            for part in parts {
                eprintln!("ToGnome::AddData (PopAndAppendConverted)");
                let _ = to_gnome_sender.send(ToGnome::AddData(part)).await;
            }
            // TODO: Now we need to fill those appended Data::empty(hash) slots with actual data.
            // This Data blocks contain all of the bottom hashes of our Content ID.
            // send all Data Blocks
            // let bottom_hashes_db_len = bottom_hashes_as_data_blocks.len() as u16;
            for (d_id, data) in bottom_hashes_as_data_blocks.into_iter().enumerate() {
                eprintln!("pushing bhadb size: {}", data.len());
                let reqs = SyncRequirements {
                    pre: vec![(c_id, new_hash)],
                    post: vec![(c_id, new_hash)],
                };
                let msg = SyncMessage::new(
                    SyncMessageType::UpdateData(c_id, curr_content_len + d_id as u16),
                    reqs,
                    data,
                );
                let parts = msg.into_parts();
                for part in parts {
                    eprintln!(
                        "ToGnome::AddData (update #2 {} len:{})",
                        curr_content_len + d_id as u16,
                        part.len()
                    );
                    let _ = to_gnome_sender.send(ToGnome::AddData(part)).await;
                }
            }
            //
            //
            //
            old_hash = new_hash;
            //TODO: pop & rebuild
            let mut rebuilt_content = Content::from(d_type, Data::empty(0)).unwrap();
            for data in &data_vec {
                let _ = rebuilt_content.push_data(data.clone());
            }
            new_hash = rebuilt_content.hash();
            eprintln!("rnew_hash: {}", new_hash);
            eprintln!("rbhs: {:?}", rebuilt_content.data_hashes());
            let reqs = SyncRequirements {
                pre: vec![(c_id, old_hash)],
                post: vec![(c_id, new_hash)],
            };
            let msg = SyncMessage::new(
                SyncMessageType::ChangeContent(
                    c_id,
                    d_type,
                    message::ChangeContentOperation::PopAndCTreeRebuild(bh_db_len),
                ),
                reqs,
                Data::empty(0),
            );
            let parts = msg.into_parts();
            for part in parts {
                eprintln!("ToGnome::AddData (PopAndCTreeRebuild)");
                let _ = to_gnome_sender.send(ToGnome::AddData(part)).await;
            }

            // send all Data Blocks
            for (d_id, data) in data_vec.into_iter().enumerate() {
                let reqs = SyncRequirements {
                    pre: vec![(c_id, new_hash)],
                    post: vec![(c_id, new_hash)],
                };
                let msg =
                    SyncMessage::new(SyncMessageType::UpdateData(c_id, d_id as u16), reqs, data);
                let parts = msg.into_parts();
                for part in parts {
                    eprintln!("ToGnome::AddData (update #2)");
                    let _ = to_gnome_sender.send(ToGnome::AddData(part)).await;
                }
            }
            // TODO: we can not send that many messages to Gnome
            // at once, so there has to be a mechanism
            // that sends those only after previous message
            // was synced in Swarm.

            // So Step #3 requires at least two additional changes to Content root hash.
            // But right now we do not have any mechanism preventing other Data changes
            // in between. If there are any and we have precalculated pre- and post- hashes
            // then those values become obsolete and entire procedure fails with some
            // invalid Data blocks somewhere in ContentTree.
            // On the other hand if we calculate every pre- and post- hash just before
            // sending a SyncMessage those other changes that happened in between will get
            // wiped out.
            // So for now it is recommended to first make sure that there is no other
            // change being submitted to given swarm that modifies given Content
            // that is undergoing extended change content process.
            // A solution involving a Reconfigure message comes to mind but for now
            // this entire procedure is complicated enough to give one a headache.

            //TODO: implement above
        } else {
            // Step #4: A SyncMessage requesting change of entire Content is issued.
            // In this step Content root hash is updated with final hash value.
            // We move all existing Data blocks aside into a HashMap<Hash, Data>
            // and starting from scratch push Data::empty(hash) one by one into CID.
            // If there happens to be a match for given hash in a hashmap we've just
            // created we take that Data and put it in place.
            //
            // Additionally we can send all remaining Data blocks in an UpdateData
            // sync message that does not change Content's root hash.
            //
            // All of above means entire Swarm is always synchronized,
            // so even if a Gnome joins in the middle of this procedure,
            //  he will stay synced (will just need to ask his Neighbors for
            // Data to catch up).
            // TODO: implement above
            let new_hash = get_root_hash(&bottom_hashes);
            // eprintln!("New hash: {}", new_hash);
            let reqs = SyncRequirements {
                pre: vec![(c_id, curr_hash.1)],
                post: vec![(c_id, new_hash)],
            };
            let msg = SyncMessage::new(
                SyncMessageType::ChangeContent(
                    c_id,
                    d_type,
                    message::ChangeContentOperation::DirectCTreeRebuild,
                ),
                reqs,
                bottom_hashes_as_data_blocks[0].clone(),
            );
            let parts = msg.into_parts();
            for part in parts {
                eprintln!("ToGnome::AddData(DirectCTreeRebuild)");
                let _ = to_gnome_sender.send(ToGnome::AddData(part)).await;
            }

            //TODO: now we need to send actual Data as well
            // TODO: we should only send Data blocks that did not exist before CC
            let reqs = SyncRequirements {
                pre: vec![(c_id, new_hash)],
                post: vec![(c_id, new_hash)],
            };
            let existing_bottom_hashes = app_data.content_bottom_hashes(c_id).unwrap();
            for (d_id, data) in data_vec.iter().enumerate() {
                if existing_bottom_hashes.contains(&data.get_hash()) {
                    eprintln!("Not sending Page {}-{} as it was not changed", c_id, d_id);
                    continue;
                }
                eprintln!("Updating Page {}-{}", c_id, d_id);
                let msg = SyncMessage::new(
                    SyncMessageType::UpdateData(c_id, d_id as u16),
                    reqs.clone(),
                    data.clone(),
                );
                let parts = msg.into_parts();
                for part in parts {
                    eprintln!("ToGnome::AddData(Update after Direct)");
                    let _ = to_gnome_sender.send(ToGnome::AddData(part)).await;
                }
            }
        }
        //
        //
        // Following is old solution
        // eprintln!(
        //     "app data received CC request… for {} with {} data blocks",
        //     c_id,
        //     data_vec.len()
        // );
        // let mut content_to_work_on = app_data.clone_content(c_id).unwrap();
        // for data in &data_vec {
        //     eprintln!("Hash of data to add: {:?}", data.get_hash().to_be_bytes());
        // }
        // let pre_hash = content_to_work_on.hash();
        // let existing_d_type = content_to_work_on.data_type();
        // // OK, so in order to apply multiple changes we need to:
        // // - verify if d_type allows for this change
        // if existing_d_type == DataType::Link {
        //     if let Ok(_hashes) = content_to_work_on.link_ti_hashes() {
        //         eprintln!("We can not change a link with TransformInfo");
        //         return;
        //     }
        // } else if existing_d_type != d_type {
        //     eprintln!("We can not change content to different DataType");
        //     return;
        // }
        // // - make sure there is multiple data blocks that need to change
        // //   and not just one, or even zero
        // let existing_hashes = content_to_work_on.data_hashes();
        // let mut new_hashes = Vec::with_capacity(data_vec.len());
        // for data in &data_vec {
        //     new_hashes.push(data.get_hash());
        // }
        // let existing_len = existing_hashes.len();
        // let new_len = new_hashes.len();
        // let mut diff_indices = vec![];
        // let mut append_indices = vec![];
        // let mut shrink_indices = vec![];
        // if existing_len <= new_len {
        //     eprintln!("existing <= new");
        //     for i in 0..existing_len {
        //         if existing_hashes[i] != new_hashes[i] {
        //             diff_indices.push(i);
        //         }
        //     }
        //     for i in existing_len..new_len {
        //         append_indices.push(i);
        //     }
        // } else {
        //     eprintln!("existing > new");
        //     //We are shrinking content
        //     for i in new_len..existing_len {
        //         shrink_indices.push(i);
        //     }
        //     for i in 0..new_len {
        //         if existing_hashes[i] != new_hashes[i] {
        //             diff_indices.push(i);
        //         }
        //     }
        // }
        // //TODO: send request to pop shrinking data blocks
        // // TODO: this can be a 3-step procedure on a swarm,
        // // and other users might perform changes in between those
        // // steps, so it is not guaranteed to succeed completely.
        // // Probably we should find a better way
        // // Maybe enqueue subsequent changes from diff_indices?
        // if !shrink_indices.is_empty() {
        //     eprintln!("We should pop some Data blocks from CID: {}", c_id);
        //     //TODO: new we need to update pre_hash for subsequent requests
        // } else if new_len - existing_len > 1 {
        //     //TODO: send request to reserve new data blocks
        //     eprintln!("We should reserve some new Data blocks for CID: {}", c_id);
        //     //TODO: new we need to update pre_hash for subsequent requests
        //     let mut new_hashes = vec![];
        //     let mut new_datas = vec![];
        //     for idx in &append_indices {
        //         new_datas.push(data_vec[*idx].clone());
        //     }
        //     for index in &append_indices {
        //         for byte in data_vec[*index].get_hash().to_be_bytes() {
        //             new_hashes.push(byte);
        //         }
        //     }
        //     let _ = app_data_send
        //         .send(ToAppData::AppendShelledDatas(
        //             c_id,
        //             Data::new(new_hashes).unwrap(),
        //             new_datas,
        //         ))
        //         .await;
        // } else if new_len - existing_len == 1 {
        //     eprintln!(
        //         "New len {} - existing len {} = {}",
        //         new_len,
        //         existing_len,
        //         new_len - existing_len
        //     );
        //     eprintln!("Append indices: {:?}", append_indices);
        //     let _ = app_data_send
        //         .send(ToAppData::AppendData(
        //             c_id,
        //             data_vec[append_indices[0]].clone(),
        //         ))
        //         .await;
        // }

        // //TODO: for every changed block apply changes one by one
        // // We assume no data was appended nor removed!!!
        // for index in diff_indices {
        //     eprintln!("we should do something with idx: {}", index);
        //     let hash_bundle = app_data.content_root_hash(c_id).unwrap();
        //     let old_data = app_data
        //         .update_data(c_id, index as u16, data_vec[index].clone())
        //         .unwrap();
        //     let new_hash_bundle = app_data.content_root_hash(c_id).unwrap();
        //     let reqs = SyncRequirements {
        //         pre: vec![(c_id, hash_bundle.1)],
        //         post: vec![(c_id, new_hash_bundle.1)],
        //     };
        //     let _data = app_data.update_data(c_id, index as u16, old_data);
        //     let msg = SyncMessage::new(
        //         SyncMessageType::UpdateData(c_id, index as u16),
        //         reqs,
        //         data_vec[index].clone(),
        //     );
        //     let parts = msg.into_parts();
        //     for part in parts {
        //         let _ = to_gnome_sender.send(ToGnome::AddData(part));
        //     }
        // }
    } else {
        eprintln!("Unable to change non existing content");
    }
}
async fn app_defined_request_task(app_msg: AppDefinedMsg, to_gnome_sender: &ASender<ToGnome>) {
    let msg = SyncMessage::new(
        SyncMessageType::AppDefined(app_msg.m_type, app_msg.c_id, app_msg.d_id),
        SyncRequirements {
            pre: vec![], // TODO: maybe we should use reqs?
            post: vec![],
        },
        app_msg.data,
    );
    let parts = msg.into_parts();
    for part in parts {
        eprintln!("ToGnome::AddData(AppDefined");
        let _ = to_gnome_sender.send(ToGnome::AddData(part)).await;
    }
}
async fn response_task(
    // _id: BlockID,
    data: SyncData,
    signed_by: GnomeId,
    app_data: &mut ApplicationData,
    to_app_mgr_send: &ASender<ToAppMgr>,
    swarm_id: SwarmID,
    missing_pages: &mut (u16, HashMap<u64, usize>),
) {
    // println!("Processing data...");
    let process_result = app_data.process(data);
    if process_result.is_none() {
        return;
    }
    // println!("Process response: {:?}", process_result);
    let SyncMessage {
        m_type,
        requirements,
        data,
    } = process_result.unwrap();

    eprintln!("Received m_type: {:?} dhash: {}", m_type, data.get_hash());
    match m_type {
        // SyncMessageType::SetManifest => {
        //     let old_manifest = app_data.get_all_data(0);
        //     if !requirements.pre_validate(0, &app_data) {
        //         eprintln!("PRE validation failed");
        //     } else {
        //         let content = Content::Data(0, ContentTree::Filled(data));
        //         let next_id = app_data.next_c_id().unwrap();
        //         let res = if next_id == 0 {
        //             app_data.append(content).is_ok()
        //         } else {
        //             app_data.update(0, content).is_ok()
        //         };
        //         // println!("Manifest result: {:?}", res);
        //         if !requirements.post_validate(0, &app_data) {
        //             eprintln!("POST validation failed");
        //             if let Ok(data_vec) = old_manifest {
        //                 let c_tree = ContentTree::from(data_vec);
        //                 let old_content = Content::Data(0, c_tree);
        //                 let res = app_data.update(0, old_content);
        //                 eprintln!("Restored old manifest {:?}", res.is_ok());
        //             } else {
        //                 let content = Content::Data(0, ContentTree::Empty(0));
        //                 let _ = app_data.update(0, content);
        //                 eprintln!("Zeroed manifest");
        //             }
        //         }
        //         let hash = app_data.root_hash();
        //         eprintln!("Sending updated hash: {}", hash);
        //         let res = to_gnome_sender.send(ToGnome::UpdateAppRootHash(hash));
        //         eprintln!("Send res: {:?}", res);
        //         // println!("Root hash: {}", app_data.root_hash());
        //     }
        // }
        SyncMessageType::AppendContent(d_type) => {
            eprintln!("AppendContent {:?} dhash: {}", d_type, data.get_hash());
            // TODO: potentially for AddContent & ChangeContent
            // post requirements could be empty
            // pre requirements can not be empty since we need
            // ContentID
            let next_id = app_data.next_c_id().unwrap();
            if !requirements.pre_validate(next_id, &app_data) {
                eprintln!("PRE validation failed for AddContent");
            } else {
                if requirements.post.len() != 1 {
                    eprintln!(
                        "POST validation failed for AddContent 1 ({:?})",
                        requirements.post
                    );
                    return;
                }
                eprintln!("Content from: {:?} {:?}", d_type, data);
                let is_data_empty = data.is_empty();
                let content = Content::from(d_type, data).unwrap();
                eprintln!("Content hash: {}", content.hash());
                let (recv_id, recv_hash) = requirements.post[0];
                if recv_id == next_id && recv_hash == content.hash() {
                    let d_type = content.data_type();
                    let main_page = if let Ok(d) = content.read_data(0) {
                        d
                    } else {
                        Data::empty(0)
                    };
                    let _res = app_data.append(content);
                    if _res.is_ok() {
                        eprintln!("Content added: {:?}", _res);
                        if is_data_empty {
                            if let Some(c_tree) = app_data.shelf.empty_cid_added(next_id, recv_hash)
                            {
                                let mem_pg = if c_tree.read(0).unwrap().is_empty() {
                                    1
                                } else {
                                    c_tree.len()
                                };
                                let u_cnt = Content::Data(d_type, mem_pg, c_tree);
                                let _ = app_data.contents.update(next_id, u_cnt);
                                eprintln!("Content {} updated from BCast", next_id);
                            }
                        }
                        // let hash = app_data.root_hash();
                        // eprintln!("Sending updated hash: {}", hash);
                        // let _res = to_gnome_sender.send(ToGnome::UpdateAppRootHash(hash));
                        // eprintln!("Send res: {:?}", res);
                        if app_data.autosave {
                            app_data.save_content_to_disk(next_id, None).await;
                        }
                        let _to_mgr_res = to_app_mgr_send
                            .send(ToAppMgr::ContentAdded(swarm_id, recv_id, d_type, main_page))
                            .await;
                    } else {
                        eprintln!("FAILED to append content: {:?}", _res.err().unwrap());
                    }
                } else {
                    eprintln!("Recv id: {}, next id: {}", recv_id, next_id);
                    eprintln!("Recv hash: {}, next hash: {}", recv_hash, content.hash());
                    eprintln!("POST validation failed for AddContent two");
                }
                // println!("Root hash: {}", app_data.root_hash());
            }
        }
        SyncMessageType::ChangeContent(c_id, d_type, operation) => {
            app_data
                .process_change_content(
                    c_id,
                    d_type,
                    operation,
                    requirements,
                    data,
                    missing_pages,
                    swarm_id,
                    to_app_mgr_send.clone(),
                )
                .await;
        }
        SyncMessageType::AppendShelledDatas(c_id) => {
            eprintln!("SyncMessageType::AppendShelledDatas");
            if !requirements.pre_validate(c_id, &app_data) {
                eprintln!("PRE validation failed for AppendShelledDatas");
                return;
            }
            //TODO: we unpack hashes from received data, and for each
            // hash we create an Data::empty(hash) that we append to
            // given c_id in order received
            // let mut bytes = data.bytes().into_iter();
            let bytes = data.bytes();
            let mut hashes = vec![];
            for hash_bytes in bytes.chunks_exact(8) {
                let hash = u64::from_be_bytes(hash_bytes.try_into().unwrap());
                hashes.push(hash);
            }
            let to_add_total = hashes.len();
            let hash_iter = hashes.iter();
            // let mut all_res_ok = true;
            let mut added_count = 0;
            for hash in hash_iter {
                let res = app_data.append_data(c_id, Data::empty(*hash));
                if res.is_ok() {
                    added_count += 1;
                } else {
                    eprintln!("Failure adding shelled data: {:?}", res.err().unwrap());
                    break;
                }
            }
            if added_count == to_add_total {
                if !requirements.post_validate(c_id, &app_data) {
                    eprintln!("POST validation failed for AppendShelledDatas");
                    // TODO: restore previous order
                    for i in 0..added_count {
                        let res = app_data.pop_data(c_id);
                        eprintln!("Pop {} result: {:?}", i, res);
                    }
                } else {
                    let hash = app_data.root_hash();
                    // eprintln!("Sending updated hash: {}", hash);
                    // let res = to_gnome_sender.send(ToGnome::UpdateAppRootHash(hash));
                    // eprintln!("Send res: {:?}", res);
                    eprintln!(
                        "Data shells appended successfully ({}, added: {})",
                        hash, added_count
                    );
                }
            } else {
                for i in 0..added_count {
                    let res = app_data.pop_data(c_id);
                    eprintln!("Pop {} result: {:?}", i, res);
                }
            }
        }
        SyncMessageType::AppendData(c_id) => {
            //TODO
            eprintln!("SyncMessageType::AppendData ");
            // eprintln!(
            //     "Sync Append bottom hashes before: {:?}",
            //     app_data.content_bottom_hashes(c_id).unwrap()
            // );
            if !requirements.pre_validate(c_id, &app_data) {
                eprintln!("PRE validation failed for AppendData");
                return;
            }
            // TODO
            let res = app_data.append_data(c_id, data);
            let (d_type, _d_len) = app_data.get_type_and_len(c_id).unwrap();
            if res.is_ok() {
                if !requirements.post_validate(c_id, &app_data) {
                    eprintln!("POST validation failed for AppendData");
                    // TODO: restore previous order
                    let res = app_data.pop_data(c_id);
                    eprintln!("Restore result: {:?}", res);
                } else {
                    let hash = app_data.root_hash();
                    // eprintln!("Sending updated hash: {}", hash);
                    // let _res = to_gnome_sender.send(ToGnome::UpdateAppRootHash(hash));
                    // eprintln!("Send res: {:?}", res);
                    if app_data.autosave {
                        app_data.save_content_to_disk(c_id, None).await;
                    }
                    eprintln!("Data appended successfully ({})", hash);
                    let _to_mgr_res = to_app_mgr_send
                        .send(ToAppMgr::ContentChanged(swarm_id, c_id, d_type, None))
                        .await;
                }
            }
        }
        SyncMessageType::RemoveData(c_id, d_id) => {
            //TODO
            eprintln!("SyncMessageType::RemoveData ");
            if !requirements.pre_validate(c_id, &app_data) {
                eprintln!("PRE validation failed for RemoveData");
                return;
            }
            // TODO
            // eprintln!(
            //     "CID-{} root hash befor remove: {}",
            //     c_id,
            //     app_data.content_root_hash(c_id).unwrap().1
            // );
            let res = app_data.remove_data(c_id, d_id);
            if let Ok(removed_data) = res {
                if !requirements.post_validate(c_id, &app_data) {
                    eprintln!("POST validation failed for RemoveData");
                    // TODO: restore previous order
                    // TODO: make sure hash after insert_data is equal to
                    //       that before removal!!!
                    let res = app_data.insert_data(c_id, d_id, removed_data);
                    // eprintln!(
                    //     "CID-{} root hash after restoration: {}",
                    //     c_id,
                    //     app_data.content_root_hash(c_id).unwrap().1
                    // );
                    eprintln!("Restore result: {:?}", res);
                } else {
                    if app_data.autosave {
                        app_data.save_content_to_disk(c_id, None).await;
                    }
                    eprintln!("Data removed successfully ({})", app_data.root_hash());
                }
            }
        }
        SyncMessageType::UpdateData(c_id, d_id) => {
            //TODO
            eprintln!(
                "SyncMessageType::UpdateData {}-{}(size: {})",
                c_id,
                d_id,
                data.len()
            );
            let (d_type, _len) = app_data.get_type_and_len(c_id).unwrap();
            // eprintln!("Len: {}", len);
            // let bot_hashes = app_data.content_bottom_hashes(c_id).unwrap();
            // for bot in bot_hashes {
            //     eprintln!("hash: {}", bot);
            // }
            if !requirements.pre_validate(c_id, &app_data) {
                eprintln!("PRE validation failed for UpdateData");
                return;
            }
            // TODO
            // let (_t, len) = app_data.get_type_and_len(c_id).unwrap();
            // eprintln!("Before update len: {}", len);
            // eprintln!("all current hashes: {}", c_id);
            // let bottoms = app_data.get_all_page_hashes(c_id).unwrap();
            // for bot in bottoms {
            //     eprintln!("hash2: {}", bot);
            // }
            let main_page_option = if d_id == 0 { Some(data.clone()) } else { None };
            let data_hash = data.get_hash();
            let res = app_data.update_data(c_id, d_id, data);
            if let Ok(updated_data) = res {
                if !requirements.post_validate(c_id, &app_data) {
                    eprintln!("POST validation failed for UpdateData");
                    // TODO: restore previous order
                    let res = app_data.update_data(c_id, d_id, updated_data);
                    eprintln!("Restore result: {:?}", res);
                } else {
                    if app_data.autosave {
                        app_data.save_content_to_disk(c_id, None).await;
                    }
                    let hash = app_data.root_hash();
                    if missing_pages.0 == c_id {
                        missing_pages.1.remove(&data_hash);
                        if missing_pages.1.is_empty() {
                            let _to_mgr_res = to_app_mgr_send
                                .send(ToAppMgr::ContentChanged(
                                    swarm_id,
                                    c_id,
                                    d_type,
                                    main_page_option,
                                ))
                                .await;
                        }
                    } else {
                        let _to_mgr_res = to_app_mgr_send
                            .send(ToAppMgr::ContentChanged(
                                swarm_id,
                                c_id,
                                d_type,
                                main_page_option,
                            ))
                            .await;
                    }
                    // eprintln!("Sending updated hash: {}", hash);
                    // let _res = to_gnome_sender.send(ToGnome::UpdateAppRootHash(hash));
                    // eprintln!("Send res: {:?}", res);
                    if app_data.autosave {
                        app_data.save_content_to_disk(c_id, None).await;
                    }
                    eprintln!("Data updated successfully ({})", hash);
                }
            } else {
                eprintln!("UpdateData failed: {}", res.err().unwrap());
            }
        }
        SyncMessageType::InsertData(_c_id, _d_id) => {
            //TODO
            // app_data.save_content_to_disk(c_id, None).await;
            eprintln!("SyncMessageType::InsertData ");
        }
        SyncMessageType::ExtendData(_c_id, _d_id) => {
            //TODO
            // app_data.save_content_to_disk(c_id, None).await;
            eprintln!("SyncMessageType::ExtendData ");
        }
        SyncMessageType::AppendMultipleContents => {
            eprintln!("AppendMultipleContents Data len:{}", data.len());
            let mut next_id = app_data.next_c_id().unwrap();
            if !requirements.pre_validate(next_id, &app_data) {
                eprintln!("PRE validation failed for AppendMultipleContents");
            } else {
                // if requirements.post.len() != 1 {
                //     eprintln!(
                //         "POST validation failed for AppendMultipleContents 1 ({:?})",
                //         requirements.post
                //     );
                //     return;
                // }
                // TODO:
                // We need to extract (d_type, root_hash) pairs from data.
                // Then for each pair we need to append it to Datastore.
                // And later we have to verify post reqs.
                let mut bts = data.bytes();
                let no_of_cids_to_add: u16 = bts.len() as u16;
                if no_of_cids_to_add % 9 != 0 {
                    eprintln!(
                        "Data len mismatch for AppendMultipleContents {}",
                        no_of_cids_to_add
                    );
                    return;
                }
                if next_id + no_of_cids_to_add - 1 > u16::MAX {
                    eprintln!(
                        "Not enough room left in Datastore for {} new Contents",
                        no_of_cids_to_add
                    );
                    return;
                }
                eprintln!("Contents to add:{} {}", bts.len(), bts.len() / 9);
                while !bts.is_empty() {
                    let d_type = DataType::Data(bts.remove(0));
                    let h_0 = bts.remove(0);
                    let h_1 = bts.remove(0);
                    let h_2 = bts.remove(0);
                    let h_3 = bts.remove(0);
                    let h_4 = bts.remove(0);
                    let h_5 = bts.remove(0);
                    let h_6 = bts.remove(0);
                    let h_7 = bts.remove(0);
                    let root_hash = u64::from_be_bytes([h_0, h_1, h_2, h_3, h_4, h_5, h_6, h_7]);
                    eprintln!("Content from: {:?} {:?}", d_type, Data::empty(root_hash));
                    let content = Content::from(d_type, Data::empty(root_hash)).unwrap();
                    eprintln!("Content hash: {}", content.hash());
                    // }
                    // let (recv_id, recv_hash) = requirements.post[0];
                    // if recv_id == next_id && recv_hash == content.hash() {
                    // let d_type = content.data_type();
                    let main_page = Data::empty(0);
                    let _res = app_data.append(content);
                    if _res.is_ok() {
                        eprintln!("Content added: {:?}", _res);
                        // app_data.shelf.empty_cid_added(next_id, root_hash);
                        if let Some(c_tree) = app_data.shelf.empty_cid_added(next_id, root_hash) {
                            let mem_pg = if c_tree.read(0).unwrap().is_empty() {
                                1
                            } else {
                                c_tree.len()
                            };
                            let u_cnt = Content::Data(d_type, mem_pg, c_tree);
                            let _ = app_data.contents.update(next_id, u_cnt);
                            eprintln!("Content {} updated from BCast", next_id);
                        }
                        // let hash = app_data.root_hash();
                        // eprintln!("Sending updated hash: {}", hash);
                        // let _res = to_gnome_sender.send(ToGnome::UpdateAppRootHash(hash));
                        // eprintln!("Send res: {:?}", res);
                        if app_data.autosave {
                            app_data.save_content_to_disk(next_id, None).await;
                        }
                        let _to_mgr_res = to_app_mgr_send
                            .send(ToAppMgr::ContentAdded(swarm_id, next_id, d_type, main_page))
                            .await;
                        next_id = app_data.next_c_id().unwrap();
                    } else {
                        eprintln!("FAILED to append content: {:?}", _res.err().unwrap());
                        eprintln!("THIS SHOULD NOT HAPPEN!");
                        break;
                    }
                }
                // TODO: figure out how/if we should do post validation
            }
        }
        SyncMessageType::AppDefined(m_type, c_id, d_id) => {
            //TODO: should we do req check?
            let app_msg = AppDefinedMsg::new(m_type, c_id, d_id, data).unwrap();
            if app_data.should_auto_forward_heap_msg() {
                // send immediately to App
                eprintln!("forwarding heap data directly to app");
                let _ = to_app_mgr_send
                    .send(ToAppMgr::FromDatastore(LibResponse::HeapData(
                        swarm_id, app_msg, signed_by,
                    )))
                    .await;
            } else {
                app_data.push_heap(app_msg, signed_by);
            }
            eprintln!("SyncMessageType::AppDefined({})", m_type);
        }
    }
}
async fn custom_request_task(
    m_type: u8,
    neighbor_id: GnomeId,
    cast_data: CastData,
    app_data: &mut ApplicationData,
    to_app_mgr_send: &ASender<ToAppMgr>,
    to_gnome_sender: &ASender<ToGnome>,
    swarm_id: SwarmID,
) {
    //TODO: Cases not cover here should be allowed to be served by dapp-lib's user
    // We need to cover different bootstrap sync requests:
    // - root hashes only of all Contents
    // - data/page hashes of specified ContentIDs
    //  In future we could define a generic sync request to send
    //   back Contents that have been tagged with specific tags.
    // - actual Content Data (aka future: Pages) for specified ContentIDs
    //   Here we should distinguish between sending all pages or only specific
    //   ones like only first page that usually consists of description of a
    //   content.
    // In order to do so, we should only take a single m_type value,
    // following bytes should be used to further specify our request
    //
    // When sending Response we should also cover the same cases as above,
    // also by using a single m_type value.
    // Special case to consider is when we are sending main Page of a Link.
    // Link has optional TransformInfo attribute, and it is necessary
    // when sideloading Pages via broadcast or other means than SyncMessages.
    if m_type != SYNC_REQUEST {
        eprintln!("Forwarding CustNeighRequest({})", m_type);
        let _ = to_app_mgr_send
            .send(ToAppMgr::FromDatastore(LibResponse::CustomNeighborRequest(
                swarm_id,
                neighbor_id,
                m_type,
                cast_data,
            )))
            .await;
        return;
    }
    // match m_type {
    //     0 => {
    let sync_requests = deserialize_requests(cast_data.bytes());
    // TODO: we have to unconditionally sync partial_data!!!
    let partial_hashes = app_data.get_partial_hashes();
    for hdata in partial_hashes.into_iter() {
        let sync_response = SyncResponse::Partial(true, hdata);
        let _ = to_gnome_sender
            .send(ToGnome::SendData(
                neighbor_id,
                NeighborResponse::Custom(
                    SYNC_RESPONSE,
                    CastData::new(sync_response.serialize()).unwrap(),
                ),
            ))
            .await;
    }
    let partial_datas = app_data.get_partial_data();
    for hdata in partial_datas.into_iter() {
        let sync_response = SyncResponse::Partial(false, hdata);
        let _ = to_gnome_sender
            .send(ToGnome::SendData(
                neighbor_id,
                NeighborResponse::Custom(
                    SYNC_RESPONSE,
                    CastData::new(sync_response.serialize()).unwrap(),
                ),
            ))
            .await;
    }
    eprintln!("Sent Partial response");
    let mut sync_req_iter = sync_requests.into_iter();
    while let Some(req) = sync_req_iter.next() {
        match req {
            SyncRequest::RootHash => {
                let root_hash = app_data.root_hash();
                let sync_response = SyncResponse::RootHash(root_hash);
                let _ = to_gnome_sender
                    .send(ToGnome::SendData(
                        neighbor_id,
                        NeighborResponse::Custom(
                            SYNC_RESPONSE,
                            CastData::new(sync_response.serialize()).unwrap(),
                        ),
                    ))
                    .await;
            }
            SyncRequest::Datastore => {
                eprintln!("{} Got SyncRequest::Datastore", swarm_id);
                // TODO: here we should trigger a separate task for sending
                // all root hashes to specified Neighbor
                // let sync_type = 0;
                let root_hash = app_data.root_hash();
                let hashes = app_data.all_content_typed_root_hashes();
                let hashes_len = hashes.len() as u16;
                for (part_no, group) in hashes.into_iter().enumerate() {
                    let sync_response =
                        SyncResponse::Datastore(part_no as u16, hashes_len - 1, root_hash, group);
                    let _ = to_gnome_sender
                        .send(ToGnome::SendData(
                            neighbor_id,
                            NeighborResponse::Custom(
                                SYNC_RESPONSE,
                                CastData::new(sync_response.serialize()).unwrap(),
                            ),
                        ))
                        .await;
                }
                eprintln!("{} Sent Datastore response", swarm_id);
            }
            SyncRequest::AllFirstPages(tags_opt) => {
                // TODO: here we should trigger a separate task for sending
                // all Content's main pages to specified Neighbor
                eprintln!("We are requested to send all first pages to neighbor.");
                if let Some(tags) = tags_opt {
                    //TODO: we send tags and all first pages to App and wait
                    // when we get response we send first pages to Neighbor
                    // (Different apps may implement different tagging strategies)
                    eprintln!("Only first pages of select Contents");

                    let next_c_id = app_data.next_c_id().unwrap();
                    let mut all_first_pages = Vec::with_capacity(next_c_id as usize);
                    for c_id in 1..next_c_id {
                        if let Ok(data) = app_data.read_data(c_id, 0) {
                            all_first_pages.push((c_id, data));
                            // let (data_type, len) =
                            //     app_data.get_type_and_len(c_id).unwrap();
                            // let sync_response = SyncResponse::Page(
                            //     c_id, data_type, 0, len, data,
                            // );
                        }
                    }
                    let _ = to_app_mgr_send
                        .send(ToAppMgr::GetCIDsForTags(
                            swarm_id,
                            neighbor_id,
                            tags,
                            all_first_pages,
                        ))
                        .await;
                } else {
                    for c_id in 1..app_data.next_c_id().unwrap() {
                        eprintln!("We need to send main page of ContentID-{}", c_id);
                        if let Ok(data) = app_data.read_data(c_id, 0) {
                            let (data_type, len) = app_data.get_type_and_len(c_id).unwrap();
                            let sync_response = SyncResponse::Page(c_id, data_type, 0, len, data);
                            // println!("Sending bytes: {:?}", bytes);
                            let res = to_gnome_sender
                                .send(ToGnome::SendData(
                                    neighbor_id,
                                    NeighborResponse::Custom(
                                        SYNC_RESPONSE,
                                        CastData::new(sync_response.serialize()).unwrap(),
                                    ),
                                ))
                                .await;
                            if res.is_ok() {
                                eprintln!("Main page of {} sent successfully.", c_id,);
                            }
                        }
                    }
                }
            }
            // SyncRequest::Hashes(c_id, d_type, h_ids) => {
            SyncRequest::Hashes(c_id, h_ids) => {
                //TODO
                eprintln!("We should send some page hashes of Contents: {:?}", c_id);
                let hash_res = if let Ok((data_type, _len)) = app_data.get_type_and_len(c_id) {
                    // if data_type == d_type {
                    if data_type == DataType::Link {
                        app_data.get_all_transform_info_hashes(c_id)
                    } else {
                        // Err(AppError::DatatypeMismatch)
                        app_data.get_all_page_hashes(c_id)
                    }
                } else {
                    Err(AppError::IndexingError)
                };
                if let Ok(mut hashes) = hash_res {
                    if !hashes.is_empty() {
                        let hashes_len = hashes.len() as u16 - 1;
                        if h_ids.is_empty() {
                            // eprintln!("We send all hashes of CID {}", c_id);
                            for i in 0..=hashes_len {
                                let hash_data =
                                    std::mem::replace(&mut hashes[i as usize], Data::empty(0));
                                let sync_response =
                                    SyncResponse::Hashes(c_id, i, hashes_len, hash_data);
                                let res = to_gnome_sender
                                    .send(ToGnome::SendData(
                                        neighbor_id,
                                        NeighborResponse::Custom(
                                            SYNC_RESPONSE,
                                            CastData::new(sync_response.serialize()).unwrap(),
                                        ),
                                    ))
                                    .await;
                                if res.is_ok() {
                                    eprintln!("Hashes [{}/{}] of {} sent", i, hashes_len, c_id);
                                } else {
                                    eprintln!("Unable to send hashes: {}", res.err().unwrap());
                                }
                            }
                        } else {
                            for h_id in h_ids {
                                if h_id <= hashes_len {
                                    let hash_data = std::mem::replace(
                                        &mut hashes[h_id as usize],
                                        Data::empty(0),
                                    );
                                    let sync_response =
                                        SyncResponse::Hashes(c_id, h_id, hashes_len, hash_data);
                                    let res = to_gnome_sender
                                        .send(ToGnome::SendData(
                                            neighbor_id,
                                            NeighborResponse::Custom(
                                                SYNC_RESPONSE,
                                                CastData::new(sync_response.serialize()).unwrap(),
                                            ),
                                        ))
                                        .await;
                                    if res.is_ok() {
                                        eprintln!(
                                            "Hashes [{}/{}] of {} sent",
                                            h_id, hashes_len, c_id
                                        );
                                    } else {
                                        eprintln!("Unable to send: {}", res.err().unwrap());
                                    }
                                }
                            }
                        }
                    }
                }
            }
            SyncRequest::Pages(c_id, d_type, _p_ids) => {
                //TODO
                eprintln!(
                    "We are requested to send some pages to neighbor ({:?}: {:?}).",
                    c_id, _p_ids
                );
                if let Ok((data_type, len)) = app_data.get_type_and_len(c_id) {
                    if data_type == d_type {
                        // eprintln!("DType: {:?}", data_type);
                        if len > 0 {
                            let total = len as u16 - 1;
                            for p_id in _p_ids {
                                if let Ok(data) = app_data.read_data(c_id, p_id) {
                                    if data.is_empty() {
                                        eprintln!("Sending empty Data for: {}-{}", c_id, p_id);
                                    }
                                    let sync_response =
                                        SyncResponse::Page(c_id, data_type, p_id, total, data);
                                    let r = to_gnome_sender
                                        .send(ToGnome::SendData(
                                            neighbor_id,
                                            NeighborResponse::Custom(
                                                SYNC_RESPONSE,
                                                CastData::new(sync_response.serialize()).unwrap(),
                                            ),
                                        ))
                                        .await;
                                    if r.is_ok() {
                                        eprintln!("Sent {}[{}/{}]", c_id, p_id, total);
                                    } else {
                                        eprintln!("Unable to send: {}", r.err().unwrap());
                                    }
                                } else {
                                    eprintln!("No Data read.");
                                }
                            }
                        } else if data_type.is_link() {
                            if let Ok(mut data_vec) = app_data.get_all_data(c_id) {
                                eprintln!("Got link data len: {}", data_vec.len());
                                let data = data_vec.remove(0);
                                let sync_response = SyncResponse::Page(c_id, data_type, 0, 0, data);
                                let r = to_gnome_sender
                                    .send(ToGnome::SendData(
                                        neighbor_id,
                                        NeighborResponse::Custom(
                                            SYNC_RESPONSE,
                                            CastData::new(sync_response.serialize()).unwrap(),
                                        ),
                                    ))
                                    .await;
                                if r.is_ok() {
                                    eprintln!("Sent {} link ", c_id);
                                } else {
                                    eprintln!("Unable to send: {}", r.err().unwrap());
                                }
                            };
                        }
                    } else if data_type == DataType::Link {
                        // TODO: this case is matched above…
                        eprintln!("Link len: {}", len);
                        if len > 0 {
                            let total = len as u16 - 1;
                            for p_id in _p_ids {
                                if let Ok((data, size)) =
                                    app_data.read_link_ti_data(c_id, p_id, d_type)
                                {
                                    let sync_response =
                                        SyncResponse::Page(c_id, d_type, p_id, size, data);
                                    let r = to_gnome_sender
                                        .send(ToGnome::SendData(
                                            neighbor_id,
                                            NeighborResponse::Custom(
                                                SYNC_RESPONSE,
                                                CastData::new(sync_response.serialize()).unwrap(),
                                            ),
                                        ))
                                        .await;
                                    if r.is_ok() {
                                        eprintln!("Sent {}[{}/{}]", c_id, p_id, total);
                                    } else {
                                        eprintln!("Unable to send: {}", r.err().unwrap());
                                    }
                                } else {
                                    eprintln!("No Data read.");
                                }
                            }
                        }
                    } else {
                        eprintln!("DType mismatch");
                    };
                } else {
                    eprintln!("Unable to get type & len for {}", c_id);
                }
            }
            SyncRequest::AllPages(c_ids) => {
                // TODO: here we should trigger a separate task for
                // each ContentID received in order to send
                // all Content's pages to specified Neighbor
                eprintln!(
                    "We are requested to send all pages of Contents: {:?}.",
                    c_ids
                );
                for c_id in c_ids {
                    eprintln!("Sending {} CID-{}", swarm_id, c_id);
                    //TODO: first we send all page hashes
                    //      second we send pages
                    if let Ok(data_vec) = app_data.get_all_data(c_id) {
                        if data_vec.is_empty() {
                            eprintln!("Get all data returned empty vector for CID-{}", c_id);
                            continue;
                        }
                        let (data_type, len) = app_data.get_type_and_len(c_id).unwrap();
                        let total = if len > 0 { len - 1 } else { 0 };

                        for (part_no, data) in data_vec.into_iter().enumerate() {
                            if data.is_empty() {
                                eprintln!("Sending empty Data for: {}-{}", c_id, part_no);
                            }
                            let sync_response =
                                SyncResponse::Page(c_id, data_type, part_no as u16, total, data);
                            let _res = to_gnome_sender
                                .send(ToGnome::SendData(
                                    neighbor_id,
                                    NeighborResponse::Custom(
                                        SYNC_RESPONSE,
                                        CastData::new(sync_response.serialize()).unwrap(),
                                    ),
                                ))
                                .await;
                            // eprintln!("To Gnome send result: {:?}", res);
                        }
                    } else {
                        //TODO
                        eprintln!("Get all data failed for CID-{}", c_id);
                    }
                }
            }
        }
    }
    //     }
    //     other => {
    //         eprintln!("Request {}", other);
    //     }
    // }
}
async fn custom_response_task(
    m_type: u8,
    neighbor_id: GnomeId,
    cast_data: CastData,
    // c_id: ContentID,
    datastore_sync: &mut Option<(u16, HashMap<u16, Vec<(DataType, u64)>>)>,
    to_app_mgr_send: &ASender<ToAppMgr>,
    swarm_id: SwarmID,
    app_data: &mut ApplicationData,
    active_reads: &mut HashMap<ContentID, ReadState>,
    incomplete_bottom_hashes: &mut HashMap<ContentID, PartialHashes>,
    swarm_name: &SwarmName,
    to_gnome_sender: &ASender<ToGnome>,
    s_storage: &PathBuf,
    i_am_founder: bool,
    max_pages_in_memory: usize,
    app_data_send: &ASender<ToAppData>,
    to_search_enigne: &ASender<SearchMsg>,
) {
    if m_type != SYNC_RESPONSE {
        eprintln!("Forwarding CustNeighResponse({})", m_type);
        let _ = to_app_mgr_send
            .send(ToAppMgr::FromDatastore(
                LibResponse::CustomNeighborResponse(swarm_id, neighbor_id, m_type, cast_data),
            ))
            .await;
        return;
    }
    // match m_type {
    //     0 => {
    if let Ok(response) = SyncResponse::deserialize(cast_data.bytes()) {
        //TODO:
        // eprintln!("Deserialized response!: {:?}", response);
        match response {
            SyncResponse::Partial(is_hash_data, data) => {
                app_data.update_partial(is_hash_data, data);
            }
            SyncResponse::RootHash(root_hash) => {
                eprintln!(
                    "RootHash response {} =? {}",
                    root_hash,
                    app_data.root_hash()
                );
                if app_data.root_hash() == root_hash {
                    let _prev_dstore_sync = std::mem::replace(datastore_sync, None);
                    let _ = to_app_mgr_send
                        .send(ToAppMgr::FromDatastore(
                            // Requestor::App,
                            LibResponse::SwarmSynced(swarm_id),
                        ))
                        .await;
                    let first_pages = load_first_pages_from_disk(&s_storage).await;
                    let until = if let Some(next) = app_data.next_c_id() {
                        next
                    } else {
                        u16::MAX
                    };
                    for curr_cid in 0..until {
                        if let Ok((local_dtype, local_hash)) = app_data.content_root_hash(curr_cid)
                        {
                            eprintln!("lcfd 11, fpages len: {:?}", first_pages.keys());
                            if let Some(content) = load_content_from_disk(
                                s_storage.clone(),
                                curr_cid,
                                local_dtype,
                                local_hash,
                                true,
                                (0, 64),
                                &first_pages,
                            )
                            .await
                            {
                                let _res = app_data.update(curr_cid, content);
                                eprintln!(
                                    "Load CID-{} from disk ok: {}",
                                    // swarm_id,
                                    curr_cid,
                                    _res.is_ok(),
                                    // main_page.len()
                                );
                            }
                        } else {
                            eprintln!("TODO: implement rainy day scenario");
                        }
                    }
                } else {
                    // We request Datastore
                    let _ = to_gnome_sender
                        .send(ToGnome::AskData(
                            GnomeId::any(),
                            None,
                            NeighborRequest::Custom(
                                SYNC_REQUEST,
                                CastData::new(serialize_requests(vec![SyncRequest::Datastore]))
                                    .unwrap(),
                            ),
                        ))
                        .await;
                }
            }
            SyncResponse::Datastore(part_no, total, root_hash, mut hashes) => {
                eprintln!("{} Got SyncResponse::Datastore({})", swarm_id, root_hash);
                let prev_dstore_sync = std::mem::replace(datastore_sync, None);
                // eprintln!(
                //     "{} PrevDSync: {:?}",
                //     swarm_id, prev_dstore_sync
                // );
                if let Some((next_awaited_part_no, mut missing_hashes)) = prev_dstore_sync {
                    // eprintln!(
                    //     "next_awaited_part_no: {}, part_no : {}, total: {}",
                    //     next_awaited_part_no, part_no, total
                    // );
                    if next_awaited_part_no != part_no {
                        missing_hashes.insert(part_no, hashes);
                        eprintln!("datastore_sync is Some again");
                        *datastore_sync = Some((next_awaited_part_no, missing_hashes));
                        return;
                    }
                    //TODO: append all existing hashes
                    //    we have cached until now to hashes
                    //    and then decide value of datastore_sync
                    let mut last_processed = part_no;
                    for i in part_no + 1..=total {
                        if let Some(mut append_hashes) = missing_hashes.remove(&i) {
                            hashes.append(&mut append_hashes);
                            last_processed = i;
                        } else {
                            break;
                        }
                    }
                    if last_processed != total {
                        *datastore_sync = Some((last_processed + 1, missing_hashes));
                        eprintln!(
                            "Waiting for SyncResponse::Datastore [{}/{}]…",
                            last_processed + 1,
                            total,
                        );
                        return;
                    }

                    // TODO: from now on, we have a complete snapshot
                    // of Swarm's datastore, we need to compare it against
                    // our own, and request missing data from neighbors
                    // and load valid data from disk
                    // let c_id = app_data.next_c_id().unwrap();
                    //
                    // TODO: now that we have introduced heads.hdr & heads.dat
                    // those two files come into play,
                    // so we need to extend following logic.
                    // We do not want load_content_from_disk read from those files for every CID
                    let mut curr_cid = 0;
                    let first_pages = load_first_pages_from_disk(&s_storage).await;

                    for (swarm_dtype, swarm_hash) in hashes {
                        eprintln!(
                            "{curr_cid} Swarm DT: {:?} Hash: {}",
                            swarm_dtype, swarm_hash
                        );
                        if let Ok((local_dtype, local_hash)) = app_data.content_root_hash(curr_cid)
                        {
                            eprintln!(
                                "{curr_cid} Local DT: {:?} Hash: {}",
                                local_dtype, local_hash
                            );
                            // let first_page = first_pages.remove(&curr_cid).unwrap();

                            // if let Ok(pg) = app_data.read_data(curr_cid, 0) {
                            //     eprintln!("Local data: {:?}", pg.bytes());
                            // }
                            if swarm_dtype == local_dtype {
                                if swarm_hash == local_hash {
                                    eprintln!("lcfd 1, fpages len: {:?}", first_pages.keys());
                                    if let Some(content) = load_content_from_disk(
                                        s_storage.clone(),
                                        curr_cid,
                                        local_dtype,
                                        local_hash,
                                        true,
                                        (0, 64),
                                        &first_pages,
                                    )
                                    .await
                                    {
                                        let main_page = if let Ok(d) = content.read_data(0) {
                                            d
                                        } else {
                                            eprintln!("unable to read 0!");
                                            Data::empty(0)
                                        };
                                        let _res = app_data.update(curr_cid, content);
                                        eprintln!(
                                            "Load {} CID-{} from disk ok: {}, first page len: {}",
                                            swarm_id,
                                            curr_cid,
                                            _res.is_ok(),
                                            main_page.len()
                                        );
                                        let _ = to_app_mgr_send
                                            .send(ToAppMgr::ContentLoadedFromDisk(
                                                swarm_id,
                                                curr_cid,
                                                local_dtype,
                                                main_page,
                                            ))
                                            .await;
                                    } else {
                                        eprintln!(
                                            "Load {:?} CID-{} from disk failed",
                                            swarm_id, curr_cid,
                                        );
                                        let all_pages = if curr_cid == 0 { true } else { false };
                                        request_content_from_any_neighbor(
                                            curr_cid,
                                            true,
                                            all_pages,
                                            None,
                                            to_gnome_sender.clone(),
                                        )
                                        .await;
                                        let _ = to_app_mgr_send
                                            .send(ToAppMgr::ContentRequestedFromNeighbor(
                                                swarm_id,
                                                curr_cid,
                                                swarm_dtype,
                                            ))
                                            .await;
                                    }
                                } else {
                                    if i_am_founder && curr_cid > 0 {
                                        //TODO: we need to distinguish
                                        // between joining a running swarm
                                        // and two neighbors starting it
                                        eprintln!("{:?} CID-{} Hashes mismatch(my: {}, his: {}), but I am founder", swarm_id,curr_cid,local_hash,swarm_hash);
                                        curr_cid += 1;
                                        // We have to assume someone has
                                        // priority over others, in case
                                        // everyone else disagrees with
                                        // founder,
                                        // he can just delete conflicting
                                        // file
                                        // we continue, because our
                                        // neighbor will go the other way
                                        continue;
                                    }
                                    if swarm_hash == 0 {
                                        eprintln!("Remote hash is zero, ignoring.");
                                    } else {
                                        let _res = app_data.update(
                                            curr_cid,
                                            Content::Data(
                                                swarm_dtype,
                                                0,
                                                ContentTree::Empty(swarm_hash),
                                            ),
                                        );
                                        eprintln!(
                                            "Update hash for CID-{}, prev: {:?}",
                                            curr_cid, _res
                                        );
                                    }
                                    let all_pages = if curr_cid == 0 { true } else { false };
                                    request_content_from_any_neighbor(
                                        curr_cid,
                                        true,
                                        all_pages,
                                        Some(neighbor_id),
                                        to_gnome_sender.clone(),
                                    )
                                    .await;
                                    let _ = to_app_mgr_send
                                        .send(ToAppMgr::ContentRequestedFromNeighbor(
                                            swarm_id,
                                            curr_cid,
                                            swarm_dtype,
                                        ))
                                        .await;
                                    eprintln!(
                                        "{:?} CID-{} Hash mismatch(disk: {} != {} swarm)",
                                        swarm_id, curr_cid, local_hash, swarm_hash
                                    );
                                }
                            } else {
                                //TODO: mismatching data types
                                // only valid scenario is when
                                // Link got transposed into Data
                                let _ = app_data.update(
                                    curr_cid,
                                    Content::Data(swarm_dtype, 0, ContentTree::Empty(swarm_hash)),
                                );
                                let all_pages = if curr_cid == 0 { true } else { false };
                                request_content_from_any_neighbor(
                                    curr_cid,
                                    true,
                                    all_pages,
                                    None,
                                    to_gnome_sender.clone(),
                                )
                                .await;
                                let _ = to_app_mgr_send
                                    .send(ToAppMgr::ContentRequestedFromNeighbor(
                                        swarm_id,
                                        curr_cid,
                                        swarm_dtype,
                                    ))
                                    .await;
                                eprintln!("CID-{} DType mismatch", curr_cid);
                            }
                        } else {
                            eprintln!("Add CID-{} with hash: {}", curr_cid, swarm_hash);
                            let _ = app_data.append(Content::Data(
                                swarm_dtype,
                                0,
                                ContentTree::Empty(swarm_hash),
                            ));
                            //TODO: we do not have this on disk
                            let all_pages = if curr_cid == 0 { true } else { false };
                            request_content_from_any_neighbor(
                                curr_cid,
                                true,
                                all_pages,
                                None,
                                to_gnome_sender.clone(),
                            )
                            .await;
                            let _ = to_app_mgr_send
                                .send(ToAppMgr::ContentRequestedFromNeighbor(
                                    swarm_id,
                                    curr_cid,
                                    swarm_dtype,
                                ))
                                .await;
                            eprintln!("CID-{} not found on disk", curr_cid);
                        }
                        curr_cid += 1;
                    }
                    // if app_data.update_app_type() {
                    //     eprintln!("{} AppType is now: {:?}", swarm_name, app_data.app_type);
                    // } else {
                    //     eprintln!("Could not update AppType after hash sync");
                    // }
                    eprintln!(
                        "{} Memory: {}/{} Pages (not fully implemented)",
                        swarm_id,
                        app_data.contents.used_memory_pages(),
                        max_pages_in_memory
                    );
                    let _ = to_app_mgr_send
                        .send(ToAppMgr::FromDatastore(
                            // Requestor::App,
                            LibResponse::SwarmSynced(swarm_id),
                        ))
                        .await;
                    // if app_data.app_type.is_some_and(|at| at.is_catalog()) {
                    let max_cid = if let Some(c_id) = app_data.next_c_id() {
                        c_id - 1
                    } else {
                        u16::MAX
                    };
                    let app_type = if let Ok(d_vec) = app_data.get_all_data(0) {
                        if d_vec.is_empty() {
                            None
                        } else {
                            let manif = Manifest::from(d_vec);
                            Some(manif.app_type)
                        }
                    } else {
                        None
                    };

                    if app_type.is_none() {
                        let _ = to_gnome_sender
                            .send(ToGnome::AskData(
                                GnomeId::any(),
                                None,
                                NeighborRequest::Custom(
                                    SYNC_REQUEST,
                                    CastData::new(serialize_requests(vec![SyncRequest::AllPages(
                                        vec![0],
                                    )]))
                                    .unwrap(),
                                ),
                            ))
                            .await;
                    }

                    let s_link = SwarmLink {
                        s_name: swarm_name.clone(),
                        app_type,
                        max_cid,
                        sender: app_data_send.clone(),
                        root_hash: app_data.root_hash(),
                        s_descr: String::new(),
                        s_tags: HashMap::new(),
                    };
                    let _ = to_search_enigne
                        .send(SearchMsg::SwarmSynced(swarm_id, s_link))
                        .await;
                } else {
                    eprintln!("Datastore is synced, why sent this?");
                }
            }
            SyncResponse::Hashes(c_id, part_no, total, hashes) => {
                eprintln!(
                    "Received hashes [{}/{}] of {} (len: {})!",
                    part_no,
                    total,
                    c_id,
                    hashes.len()
                );
                if let Ok((d_type, _len)) = app_data.get_type_and_len(c_id) {
                    if matches!(d_type, DataType::Link) {
                        let _upd_res =
                            app_data.update_transformative_link(true, c_id, part_no, total, hashes);
                        // eprintln!("Update res: {:?}", upd_res);
                    } else {
                        //TODO: not yet implemented
                        if part_no == 0 && part_no == total {
                            let mut data_vec = Vec::with_capacity(hashes.len() >> 3);
                            let bytes = hashes.bytes();
                            for chunk in bytes.chunks_exact(8) {
                                let hash = u64::from_be_bytes(chunk.try_into().unwrap());
                                // eprintln!("Hash from Neighbor: {}", hash);
                                data_vec.push(Data::empty(hash));
                            }

                            let mem_size = data_vec.len() as u16;
                            let ct = ContentTree::from(data_vec);
                            let c = Content::Data(d_type, mem_size, ct);
                            // eprintln!(
                            //     "New bottom hashes: {:?}",
                            //     c.data_hashes()
                            // );
                            let new_hash = c.hash();
                            let (_type, old_hash) = app_data.content_root_hash(c_id).unwrap();
                            if old_hash == new_hash {
                                let _old_c = app_data.update(c_id, c).unwrap();
                                // eprintln!(
                                //     "Updated Content {} with hashes",
                                //     c_id
                                // );
                            } else {
                                eprintln!(
                                    "Can not update CID {} since old {} != {} new",
                                    c_id, old_hash, new_hash
                                );
                            }
                        } else {
                            eprintln!("Got Hashes of {} [{}/{}]", c_id, part_no, total);
                            let mut p_h =
                                if let Some(e_p_h) = incomplete_bottom_hashes.remove(&c_id) {
                                    e_p_h
                                } else {
                                    PartialHashes::new(total)
                                };
                            if p_h.add_part(part_no, hashes) {
                                // eprintln!("We've got all we need");
                                let mut c_tree = ContentTree::empty(0);
                                for data in p_h.data_vec() {
                                    for chunk in data.bytes().chunks_exact(8) {
                                        let hsh = u64::from_be_bytes(chunk.try_into().unwrap());
                                        let _ = c_tree.append(Data::empty(hsh));
                                    }
                                }
                                let c = Content::Data(d_type, 1, c_tree);
                                // eprintln!(
                                //     "New bottom hashes: {:?}",
                                //     c.data_hashes()
                                // );
                                let new_hash = c.hash();
                                let (_type, old_hash) = app_data.content_root_hash(c_id).unwrap();
                                if old_hash == new_hash {
                                    let _old_c = app_data.update(c_id, c).unwrap();
                                } else {
                                    eprintln!(
                                        "2 Can not update CID {} since old {} != {} new",
                                        c_id, old_hash, new_hash
                                    );
                                }
                            } else {
                                incomplete_bottom_hashes.insert(c_id, p_h);
                            }
                        }
                    }
                }
            }
            SyncResponse::Page(c_id, data_type, page_no, total, data) => {
                eprintln!("CID-{} Page #{}/{}", c_id, page_no, total);
                let d_empty = data.is_empty();
                if d_empty && data.get_hash() == 0 {
                    eprintln!("Ignoring zero hashed empty data.");
                    return;
                }
                //TODO: make it proper
                if page_no == 0 {
                    eprintln!(
                        "We've got main page of {}, data type: {:?}",
                        c_id, data_type
                    );
                    if let Ok((d_type, len)) = app_data.get_type_and_len(c_id) {
                        eprintln!("CID {} already exists, len: {}", c_id, len);
                        if d_type == DataType::Link {
                            // eprintln!("DT is Link");
                            if len > 1 {
                                // eprintln!("Update existing Link");
                                let res = app_data
                                    .update_transformative_link(false, c_id, page_no, total, data);
                                if res.is_ok() && !d_empty {
                                    update_active_reads(
                                        active_reads,
                                        &c_id,
                                        page_no,
                                        app_data_send,
                                    )
                                    .await;
                                }
                            } else {
                                // eprintln!("Create new Link");
                                let link_result = data_to_link(data);
                                if let Ok(link) = link_result {
                                    let res = app_data.update(c_id, link);
                                    // eprintln!("Update result: {:?}", res);
                                    if res.is_ok() && !d_empty {
                                        update_active_reads(
                                            active_reads,
                                            &c_id,
                                            page_no,
                                            app_data_send,
                                        )
                                        .await;
                                    }
                                } else {
                                    eprintln!("Could not create link ");
                                }
                            }
                        } else {
                            // eprintln!("Inserting page 0 of non-Link content");

                            eprintln!("New page #0 hash: {} [{:?}]", data.get_hash(), data);
                            let res = app_data.update_data(c_id, page_no, data.clone());
                            if res.is_ok() && !d_empty {
                                update_active_reads(active_reads, &c_id, page_no, app_data_send)
                                    .await;
                                let _ = to_search_enigne
                                    // FirstPages(SwarmID, SwarmName, Vec<(ContentID, DataType, Data)>),
                                    .send(SearchMsg::FirstPages(
                                        swarm_id,
                                        swarm_name.clone(),
                                        vec![(c_id, d_type, data.clone())],
                                    ))
                                    .await;
                                // We send an update to print content
                                // on screen
                                let _ = to_app_mgr_send
                                    .send(ToAppMgr::ContentChanged(
                                        swarm_id,
                                        c_id,
                                        d_type,
                                        Some(data),
                                    ))
                                    .await;
                                eprintln!("C-{} Page #{} update result: ok", c_id, page_no,);
                                // if c_id == 0 {
                                //     let updated = app_data.update_app_type();
                                //     if updated {
                                //         eprintln!(
                                //             "{} Updated AppType: {:?}",
                                //             swarm_id, app_data.app_type
                                //         );
                                //         let _ = to_app_mgr_send
                                //             .send(ToAppMgr::FromDatastore(
                                //                 // requestor,
                                //                 LibResponse::AppType(
                                //                     swarm_id,
                                //                     swarm_name.clone(),
                                //                     app_data.app_type,
                                //                 ),
                                //             ))
                                //             .await;
                                //     }
                                // }
                            } else {
                                eprintln!(
                                    "CID-{} hashes: {:?}",
                                    c_id,
                                    app_data.content_bottom_hashes(c_id)
                                );
                                eprintln!(
                                    "{:?} C-{} Page #{} update failed: {:?}",
                                    swarm_id,
                                    c_id,
                                    page_no,
                                    res.err().unwrap()
                                );
                            }
                        }
                    } else if data_type < DataType::Link {
                        // eprintln!("Create new Data");
                        if c_id > 0 {
                            let _ = to_app_mgr_send
                                .send(ToAppMgr::ContentAdded(
                                    swarm_id,
                                    c_id,
                                    data_type,
                                    data.clone(),
                                ))
                                .await;
                        }
                        let _res = app_data
                            .update(c_id, Content::Data(data_type, 1, ContentTree::Filled(data)));
                        if _res.is_ok() && !d_empty {
                            update_active_reads(active_reads, &c_id, page_no, app_data_send).await;
                        }
                    } else {
                        eprintln!("Create new Link 2");
                        let _ = to_app_mgr_send
                            .send(ToAppMgr::ContentAdded(
                                swarm_id,
                                c_id,
                                data_type,
                                data.clone(),
                            ))
                            .await;
                        let link_result = data_to_link(data);
                        if let Ok(link) = link_result {
                            let _res = app_data.update(c_id, link);
                            if _res.is_ok() && !d_empty {
                                update_active_reads(active_reads, &c_id, page_no, app_data_send)
                                    .await;
                            }
                        // eprintln!("Update result: {:?}", res);
                        } else {
                            eprintln!("Failed to create a link: {:?}", link_result.err().unwrap());
                        }
                    }
                } else if let Ok((d_type, len)) = app_data.get_type_and_len(c_id) {
                    if d_type == data_type {
                        // let res = app_data.append_data(c_id, data);
                        let res = app_data.update_data(c_id, page_no, data);
                        if res.is_ok() && !d_empty {
                            update_active_reads(active_reads, &c_id, page_no, app_data_send).await;
                            eprintln!("C-{} Page #{} update result: ok", c_id, page_no,);
                        } else {
                            eprintln!(
                                "{:?} C-{} Page #{} update error: {:?}",
                                swarm_id,
                                c_id,
                                page_no,
                                res.err().unwrap()
                            );
                        }
                    } else if d_type == DataType::Link {
                        let res =
                            app_data.update_transformative_link(false, c_id, page_no, total, data);
                        // println!("Update TI result: {:?}", res);
                        if res.is_ok() && !d_empty {
                            update_active_reads(active_reads, &c_id, page_no, app_data_send).await;
                        }
                    } else {
                        eprintln!(
                            "Error: Stored:{:?} len:{}\nreceived:{:?} len:{}",
                            d_type, len, data_type, total
                        );
                    }
                } else {
                    eprintln!("Datastore couldn't find ContentID {}", c_id);
                }
            }
        }
    }
    //     }
    //     other => {
    //         eprintln!("Unhandled response {}", other);
    //     }
    // }
}
async fn read_data_task(
    requestor: Requestor,
    storage: &PathBuf,
    c_id: ContentID,
    mut starting_page: u16,
    last_page: Option<u16>,
    active_reads: &mut HashMap<ContentID, ReadState>,
    datastore_sync: &Option<(u16, HashMap<u16, Vec<(DataType, u64)>>)>,
    to_app_mgr_send: &ASender<ToAppMgr>,
    swarm_id: SwarmID,
    app_data: &mut ApplicationData,
    swarm_name: &SwarmName,
    to_gnome_sender: &ASender<ToGnome>,
    app_data_send: &ASender<ToAppData>,
    to_search_enigne: &ASender<SearchMsg>,
) {
    // TODO: make use of active_reads
    // if c_len <= 64 we can send entire Content at once,
    // provided we have that Data in Ram or on disk.
    // In any other case we should request Gnome for given Page.
    // When we receive a Page we store it in Datastore and
    // update active_reads so that we know this piece is not missing
    // anymore
    eprintln!(
        "ToAppData::ReadData({}) when DStore synced: {}",
        c_id,
        datastore_sync.is_none()
    );
    //TODO: find a way to decide if we are completely synced with swarm, or not
    //      if not request to sync from any Neighbor
    // send back data in chunks of 64
    if datastore_sync.is_some() {
        eprintln!("{:?} Not synced", swarm_id);
        let _ = to_app_mgr_send
            .send(ToAppMgr::FromDatastore(
                // requestor,
                LibResponse::ReadError(swarm_id, c_id, AppError::AppDataNotSynced),
            ))
            .await;
        return;
    }
    let type_and_len_result = app_data.get_type_and_len(c_id);
    if type_and_len_result.is_err() {
        eprintln!("Unable to get type and len");
        let error = type_and_len_result.err().unwrap();
        match requestor {
            Requestor::App => {
                let _ = to_app_mgr_send
                    .send(ToAppMgr::FromDatastore(
                        // requestor,
                        LibResponse::ReadError(swarm_id, c_id, error),
                    ))
                    .await;
            }
            Requestor::Search => {
                let _ = to_search_enigne
                    .send(SearchMsg::ReadError(swarm_id, c_id, error))
                    .await;
            }
        }
        return;
    }
    let (d_type, len) = type_and_len_result.unwrap();
    let (t, root_hash) = app_data.content_root_hash(c_id).unwrap();
    eprintln!("Start page: {starting_page},last: {:?}", last_page);
    let mut read_to_page_incl = if len < starting_page.saturating_add(64) {
        len.saturating_sub(1)
    } else {
        starting_page.saturating_add(64)
    };
    if let Some(l_p) = last_page {
        // This is how we ask for last page (maybe in future can be extended to last but Nth page…)
        if l_p < starting_page {
            let difference = starting_page - l_p;
            starting_page = len.saturating_sub(difference - 1);
            read_to_page_incl = len - 1;
        } else if l_p < read_to_page_incl {
            // eprintln!("read_to_page_incl is now: {l_p}");
            read_to_page_incl = l_p;
        }
    }

    let get_data_result = if len <= 64 {
        if starting_page == 0 && read_to_page_incl >= len {
            eprintln!("get_all_data");
            app_data.get_all_data(c_id)
        } else {
            eprintln!("get_data_range {starting_page}-{read_to_page_incl}");
            app_data.get_data_range(c_id, starting_page, read_to_page_incl)
        }
    } else {
        eprintln!("2get_data_range {starting_page}-{read_to_page_incl}");
        app_data.get_data_range(c_id, starting_page, read_to_page_incl)
    };
    eprintln!("gte_data_result: {:?}", get_data_result);
    if let Ok(mut data_vec) = get_data_result {
        //
        //  we scan data_vec for empty data…
        //
        let mut data_missing = vec![];
        for (i, dta) in data_vec.iter().enumerate() {
            if dta.is_empty() {
                eprintln!("{} still missing: {}", c_id, i as u16 + starting_page);
                data_missing.push(i as u16 + starting_page);
            }
        }
        if !data_missing.is_empty() {
            if data_missing.len() == 1 && data_missing[0] == 0 {
                eprintln!("We should only read first page!");
            }
            // …and then try to load missing Data either from
            // local storage…
            let disk_path = storage.join(swarm_name.to_path());
            let first_pages = if starting_page == 0 {
                load_first_pages_from_disk(&disk_path).await
            } else {
                HashMap::new()
            };
            eprintln!("lcfd 22 TODO: spawn a dedicated async task for it!");
            if let Some(c_from_store) = load_content_from_disk(
                disk_path,
                c_id,
                d_type,
                root_hash,
                false,
                (data_missing[0], data_missing[data_missing.len() - 1]),
                &first_pages,
            )
            .await
            {
                let mut data_filled_from_storage = vec![];
                for d_id in &data_missing {
                    if let Ok(data) = c_from_store.read_data(*d_id) {
                        if !data.is_empty()
                            && data_vec[(*d_id - starting_page) as usize].get_hash()
                                == data.get_hash()
                        {
                            data_vec[(*d_id - starting_page) as usize] = data;
                            data_filled_from_storage.push(*d_id - starting_page);
                        } else if *d_id == 0 {
                            // AppData should have first pages loaded already
                            eprintln!("Should we load first pages here?");
                        }
                    }
                }
                data_missing.retain(|&el| !data_filled_from_storage.contains(&el));
            } else {
                eprintln!("Unable to load content from disk!");
            }

            if !data_missing.is_empty() {
                eprintln!("Data for {} is still not empty", c_id);
                //  …or from neighbors.
                //
                // We need to store internaly existing pages
                // so that when we get response from storage/network
                // we can fill in missing pages and send back complete
                // Content to user.
                // Or we could immediately send what we have and later
                // send some additional Data as it comes.
                let mut h_miss = HashSet::with_capacity(data_missing.len());
                for p_miss in &data_missing {
                    h_miss.insert(*p_miss);
                }
                // TODO: rework this entire logic
                active_reads.insert(
                    c_id,
                    ReadState::new(len, requestor, starting_page >> 6, h_miss),
                );

                // OK, so now we do not need to chunk it
                // TODO: But maybe we could ask for up to 680 pages at once…
                let dmall = data_missing.chunks_exact(680);
                let rmd = dmall.remainder();
                for dmc in dmall {
                    let sync_requests: Vec<SyncRequest> =
                        vec![SyncRequest::Pages(c_id, d_type, dmc.to_vec())];
                    let _res = to_gnome_sender
                        .send(ToGnome::AskData(
                            GnomeId::any(),
                            None,
                            NeighborRequest::Custom(
                                SYNC_REQUEST,
                                CastData::new(serialize_requests(sync_requests)).unwrap(),
                            ),
                        ))
                        .await;
                }
                if !rmd.is_empty() {
                    let sync_requests: Vec<SyncRequest> =
                        vec![SyncRequest::Pages(c_id, d_type, rmd.to_vec())];
                    let _rem = to_gnome_sender
                        .send(ToGnome::AskData(
                            GnomeId::any(),
                            None,
                            NeighborRequest::Custom(
                                SYNC_REQUEST,
                                CastData::new(serialize_requests(sync_requests)).unwrap(),
                            ),
                        ))
                        .await;
                }
                return;
            }
        } else {
            // We have all data for chunk 0, so we should iterate till
            // we no longer have all pages required and then update active_reads
            // if needed
            if read_to_page_incl < len && read_to_page_incl > starting_page + 63 {
                // eprintln!(
                //     "ReadNextChunk 2 r2pi: {read_to_page_incl}, sp:{}",
                //     starting_page << 6
                // );
                let _ = app_data_send
                    .send(ToAppData::ReadNextChunk(
                        requestor,
                        c_id,
                        64 + starting_page,
                    ))
                    .await;
            }
        }
        eprintln!(
            "AppData Sending back contents of {}, starting from: {starting_page}",
            c_id
        );
        // let calculated_hash =
        // if c_id == 0 {
        //     eprintln!("Sending read result with {} data blocks", data_vec.len());
        // }

        // ReadSuccess sends data in chunks
        // of up to 64 pieces
        // let chunk_no: u16 = starting_page >> 6;
        let is_last: bool = read_to_page_incl >= len; // == ?
        if is_last {
            active_reads.remove(&c_id);
        }
        match requestor {
            Requestor::App => {
                let _ = to_app_mgr_send
                    .send(ToAppMgr::FromDatastore(LibResponse::ReadSuccess(
                        swarm_id,
                        swarm_name.clone(),
                        c_id,
                        t,
                        starting_page,
                        // chunk_no,
                        is_last,
                        data_vec,
                    )))
                    .await;
            }
            Requestor::Search => {
                let _ = to_search_enigne
                    // ReadSuccess(SwarmID, SwarmName, ContentID, DataType, Vec<Data>),
                    .send(SearchMsg::ReadSuccess(
                        swarm_id,
                        swarm_name.clone(),
                        c_id,
                        t,
                        // chunk_no,
                        // is_last,
                        data_vec,
                    ))
                    .await;
            }
        }
    } else {
        // TODO: we should check all_data_result error type
        // and if possible try to load missing Data either from
        // local storage or from neighbors.
        //
        // TODO: Build timer logic to ping AppDatas about reads
        let error = get_data_result.err().unwrap();
        eprintln!("AppData error {} when reading contents of {}", error, c_id);
        if matches!(error, AppError::ContentEmpty) {
            eprintln!("got ContentEmpty");
            let sync_requests: Vec<SyncRequest> = vec![SyncRequest::AllPages(vec![c_id])];
            let _ = to_gnome_sender
                .send(ToGnome::AskData(
                    GnomeId::any(),
                    None,
                    NeighborRequest::Custom(
                        SYNC_REQUEST,
                        CastData::new(serialize_requests(sync_requests)).unwrap(),
                    ),
                ))
                .await;
            let mut h_miss = HashSet::with_capacity(64);
            for p_miss in 0..64 {
                h_miss.insert(p_miss);
            }
            active_reads.insert(c_id, ReadState::new(len, requestor, 0, h_miss));
            if matches!(requestor, Requestor::App) {
                let _ = to_app_mgr_send
                    .send(ToAppMgr::FromDatastore(LibResponse::DownloadingPages(
                        swarm_id, c_id, d_type,
                    )))
                    .await;
            }
        // } else if matches!(error, AppError::IndexingError) {
        //     // TODO: content non-existent
        } else if matches!(requestor, Requestor::App) {
            let _ = to_app_mgr_send
                .send(ToAppMgr::FromDatastore(
                    // requestor,
                    LibResponse::ReadError(swarm_id, c_id, error),
                ))
                .await;
        }
    }
}

fn determine_storage_policy(
    my_id: GnomeId,
    app_type: Option<AppType>,
    s_name: &SwarmName,
    is_any_content_marked_by_search_engine: bool,
    storage_rules: &Vec<(StorageCondition, StoragePolicy)>,
) -> StoragePolicy {
    // TODO: determine what storage rule to follow
    // There can be different scenarios where such rule can change
    // For example if a user changes search queries some contents
    // from a swarm might get included for storage,
    // others might get removed.
    // Also when user modifies storage rules a swarm might need to
    // change its policy.
    // So, in order for this to work we need to define a mechanism
    // to cover all such cases.
    // In order to work we need to know if any Content from given Swarm
    // is marked as a search result. if it is, we need a list of those
    // contents.
    // So this is a task for search engine to inform every swarm that
    // has some valuable contents for the user.
    //
    // Also if some contents are no longer important search engine
    // should inform given Swarm about it.
    // Then we apply one of general rules.
    //
    // So upon startup we pick a rule from general rules.
    // And if we get a notification from Search Engine,
    // we toggle between general and SearchMatching rules.
    //
    // We should always pick a rule that is higher in storage.rules file.
    eprintln!("in determine_storage_policy");
    eprintln!(" my id: {my_id}, app_type: {app_type:?}, s_name: {s_name}, search match: {is_any_content_marked_by_search_engine}");
    for (cond, pol) in storage_rules {
        if cond.is_met(
            my_id,
            app_type,
            s_name,
            is_any_content_marked_by_search_engine,
        ) {
            return pol.clone();
        }
    }
    StoragePolicy::Forget
}
// An entire application data consists of a structure called Datastore.
// There is also a helper change_reg useful for syncing.

// Datastore is a binary tree whose leafs store Content.
// It is constructed in such a way that when we traverse it from top
// to bottom we also fill a 16-bit registry, we put 0 when we go left, and 1 when
// we go right. Then we shift the register by one bit to the left.
// This 16-bit registry is ContentID. When we have a small amount of CIDs in our
// Datastore, CIDs are small and Datastore tree is also small - it consists of
// just a few layers, or floors.

// Content within Datastore can be identified with ContentID.
// First ContentID=0 should always define the ApplicationManifest
// in a form of HashMap<u8,Vec<u8: max 63 bytes>>.

// Once given ContentID is assigned with some specific Content constructor,
// other than a Link, no other type of constructor can be assigned to given CID.
// After given ContentID is assigned there is no going back, we can not remove it
// from Datastore, but we can update it within given Datatype.
// This is to prevent any existing links to given content from becoming invalid.
// Only if given ContentID is a Link it can be set to any other type of data.
// A Link can not point to other link. It can only point to
// a non-empty and non-link ContentID.
// If we try to create a Link to a Link, then it is simply cloned.
// You could for example clone applications default interface phrases ("File", "Open"...)
// and change them within your own Data app. Then you go back to originating application
// and set your preferred phrases to those you just created in your Data app.
// This way users can customize apps in any way they wish.

// Datastore is a binary tree storing in it's nodes references to content trees.
// This is in order to enable fast synchronization of data between gnomes.
// First you only exchange (CID,Hash) pairs with neighbors and when you see
// they are different, you sync them to match with the swarm's.

// A receiving gnome will see that list of (CID, hash) pairs and compare them one by one
// with his hashes. If they are not the same, he will add given CID to unsynced_cids
// list. Once he finds the first CID that matches his own he will know that remaining
// CIDs are also the same, since they were ordered by their update time.
// He can skip the verification of items following CID with hash equal to what he has.
// If all of received hashes are different two things can happen:
// - we request a subsequent list of most recently updated CIDs if such exists,
// - or we request our neighbor to send all the hashes of CID he has in his storage.
// The second option might consist of up to 640 messages exchanged between gnomes
// (2 byte CID + 8 byte hash = 10 byte per Content
// 10 bytes * 65536 = 655360 bytes
// and we assume data limit in a single DGram to be 1024 bytes).
// The amount of DGrams sent can be reduced by sending Datastore hashes in order
// from top to bottom, layer by layer, left to right. A single 1024 byte
// Data will contain 128 hashes, enough to transmit all Datastore's layer 7 hashes.
// But four DGrams with 4 Data containing 512 hashes will cover entire layer 9.

// This procedure needs to be dynamic.
// We first have to determine size of Datastore. Now we can calculate how many
// layers it consists of (when we view it as a binary tree, layer one has one, root
// element, layer two has two elems, layer three has four and so on).
// If we have no more than 128 CIDs one message will contain every Content root hash.
// Between 129-256 - two messages will do,
// 257-512 - 4 messages,
// 513-1024 - 8 msgs,
// ...2048 - 16,
// ...4096 - 32,
// ...8192 - 64,
// ...16k  - 128,
// ...32k  - 256,
// ...64k  - 512.

// Simplest procedure will gather all Content root hashes available (with possible
// retransmissions) in ordered fashion, and then install them as Phantom content into
// Datastore.

// For up to 512 CID simplest method is enough.
// Later a more sophisticated method can be implemented.

// If an application data is ordered by how frequent it is changed, we might
// only need to sync one part of Datastore's tree that has changed.

// An example of more complicated procedure:
// If we have more than 512 CIDs defined, we first send 4 DGrams with layer-9 hashes
// and construct a Datastore consisting of those 9 layers only.
// Then we compare each of these hashes with our own, if they are different
// we save that layer-9 masked CID. We collect all those masked CIDs and send
// them in a single request message to a neighbor.
// For each l9mCID neighbor responds with a single message containing sub-datastore
// for that l9mCID branch. In our root Datastore we substitute given l9mCID
// Phantom data with sub-datastore we just received. And so on for every other we
// requested.
// Up to 517 messages will get sent, excluding retransmissions, for Datastore pre-sync.

// This will minimize the amount of bytes required to be sent over network for
// synchronization.

// Using above procedure we have determined which CIDs need to be synced.

// Now we need to synchronize each content whose CID is marked for syncing.
// We have three options at hand:
// 1. We only store a root hash for given CID, since we don't need actual contents.
//    So by this moment we are done with this CID, since previous procedure has
//    fulfilled this requirement.
// 2. We ask our Neighbor to send us only datahashes of given CID and not actual Data
//    Depending on size of given Content it may be up ta about 65536 * 8 bottom
//    hashes, so this will require sending at most 512 DGrams per Content.
//    Now we can compare received Data hashes with our own and request only those
//    that do not match. Some Data might have been shifted, so we need to consider this.
// 3. We ask our Neighbor(s) for all Data chunks for given CID
//    Here it can take up to 65536 DGrams per Content.
// Depending on networking and storage conditions we may only synchronize most important
// CIDs, keeping less important CIDs either in Phantom mode or entirely bodyless,
// or something in between.

// If we decide not to download any Content only it's root hashes this will take up to
// 65536 * 8 bytes, half a Mibibyte.

// If we decide to store all the hashes and none of the Data then it will take up to
// 65536 CIDs * 65536 data hashes * 8 bytes per hash = 32Gibibytes of data hashes,
// and twice that much when we also count non-data hashes.

// If we decide to store all Data of all Contents then it would take up to
// 65536 CID * 65536 Data slots * 1024 bytes = 4 Tibibytes.

// So it is clear that an average gnome will only store content root hashes,
// downloading only Data chunks when necessary to provide application's functionality.
// This requires that all messages that Gnomes are sending have to include
// final root hashes of all Contents that given message will influence.
// Also all the starting root hashes of Contents that are required for
// given message to be processed by the application.
// This way all the gnomes will always stay synced with each other.
// Application logic will take accepted message and verify all the starting
// root hashes declared in given message, if they are not matching, message is
// discarded, and this event may be logged, if application supports logging.
// If a message uses some Content, but it was not declared in starting root hashes,
// it is also discarded.
// After above requirements are met we can evaluate given message.
// When evaluating application produces (CID, final hash) pairs of all the Contents
// that will be affected by given message. Only if pairs provided by evaluator
// are matching those contained in message by both their numbers and values given
// message is applied to Datastore.
// Now all provided CIDs root hashes are updated.
// All messages are signed and authorized against defined Requirements, so it is
// not possible for a random Gnome to mess up applications Datastore.

// It is very easy to detect when someone with Capabilities is trying to
// misbehave by any gnome that contains all required Contents and has the
// Proof of wrongdoing.

// There are two validation layers:
// - first one only verifies that starting root-hashes of CID match those in
//   Datastore, and application logic does not require any additional CIDs to work,
// - second one can only be used by Gnomes containing all necessary Content Data
//   and in addition to first validation runs application layer validation.

// The Proof consists of a Data (or multiples of Data) that contains information,
// that can be used by application's validate function to show that given message
// should be discarded. Now every gnome can validate that given data is indeed in
// Datastore, and can run the required validation on it's own.
// Once given message is proven to be invalid it gets reverted and Gnome is being
// Suspended.

// When syncing, all content should be stored in byte chunks of up to 1024 bytes each.
// Those chunks should be stored in a BHTree containing as many Leafs as needed to store
// them. All non-leaf nodes in BHTree should contain a hash that is built from
// hashes of both of his left and right children.
// This way we can easily detect which chunks of data are to be synced and request
// them from neighbors. No need to exchange entire data structures when only one byte
// has changed.
// But our neighbor needs to dedicate his resources for data structure
// conversion into BHT and data transfer over network.

// In some cases BHT may be the default representation of a data structure, then
// no conversion will be needed.
// When BHT is the default representation, we can define smart update procedures
// in order to shift bytes in Leafs left and right
// for inserting/replacing/deleting parts of that structure.
// BHT requires only around 2% overhead for storing hashes while allowing for fast
// synchronization.

// When downloading an external Link we send a resource request to Manager.
// His job is to localize given resource and send it back.
// This resource should be sent in serialized form of 1024 byte chunks,
// since other applications might have different type definitions than ours
// while still storing the same data.
// Now we can store this data locally in order to prevent from repeating same requests.

// We can also open a Link, but only if our environment allows for it to be open.
// This will cause our environment to switch from current application to that hidden
// under the link and selecting linked data.

// In case of an internal Link we have the data at hand, no request needed.

// One powerful concept to implement is to allow for changing ApplicationManifest
// while operating an app.
// This can serve many purposes like for example in a Voting app where you have
// multiple phases: you first need to have a Discussion over given problem,
// then you come up with one or multiple solutions, later you can submit solutions
// and after that enable voting for some specified timeframe, and so on and on.
// During each State an app shape-shifts between different modes of operation, while the
// data structures stay the same. Some structures may be read-only in one phase,
// and editable in another.

// yeah, tests... ... ...

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use crate::storage::StoragePolicy;
    use crate::ApplicationData;

    use super::ContentID;
    use super::Data;
    use super::SyncData;
    use super::SyncMessage;
    use super::SyncMessageType;
    use super::SyncRequirements;

    #[test]
    fn test_split_merge() {
        let mut bytes: Vec<u8> = Vec::with_capacity(1024);
        for i in 0 as u8..=112 {
            bytes.push(i);
            bytes.push(8);
            bytes.push(7);
            bytes.push(6);
            bytes.push(5);
            bytes.push(4);
            bytes.push(3);
            bytes.push(2);
            bytes.push(1);
        }
        eprintln!(
            "Orig len: {}  [{}, {}, {}]",
            bytes.len(),
            bytes[0],
            bytes[1],
            bytes[2]
        );
        let data = Data::new(bytes).unwrap();
        let orig_len = data.len();
        let pre: Vec<(ContentID, u64)> = vec![(0, 0)];
        let post: Vec<(ContentID, u64)> = vec![];
        let requirements = SyncRequirements { pre, post };
        let m = SyncMessage {
            m_type: SyncMessageType::AppendMultipleContents,
            requirements,
            data,
        };
        let parts = m.into_parts();
        // let mut idx:Vec<u64>=vec![];
        // let mut hm:HashMap<u64,Data>=HashMap::new();

        let mut app_data = ApplicationData::new(
            Some(crate::app_type::AppType::Catalog),
            PathBuf::new(),
            false,
            (StoragePolicy::All, vec![]),
            false, // heap auto forward
        );

        let mut m_back: Option<SyncMessage> = None;
        for p in parts {
            if let Some(r) = app_data.process(p) {
                m_back = Some(r);
                break;
            }
        }
        assert!(m_back.is_some());
        let m_back = m_back.unwrap();
        let data_back = m_back.data.bytes();
        let back_len = data_back.len();
        eprintln!(
            "Back len: {}  [{}, {}, {}]",
            data_back.len(),
            data_back[0],
            data_back[1],
            data_back[2]
        );
        assert_eq!(orig_len, back_len);
    }
}
