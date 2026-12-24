// Original synthetic LCF data, no game assets. Build with the same liblcf as Kai.
#include <lcf/ldb/reader.h>
#include <lcf/lmt/reader.h>
#include <lcf/lmu/reader.h>
#include <lcf/rpg/database.h>
#include <lcf/rpg/treemap.h>
#include <lcf/rpg/map.h>
#include <lcf/reader_util.h>
#include <filesystem>
#include <fstream>
#include <iostream>
#include <stdexcept>
#include <string>
namespace fs=std::filesystem;
using namespace lcf;
using namespace lcf::rpg;
struct Sample { std::string actor, message, menu; };
Sample sample(const std::string& lang) {
 if (lang=="jp" || lang=="masked") return {"テスト", "こんにちは、テストです。", lang=="masked" ? "Save this game and return to the main menu. Load an existing save file or start a new adventure." : "物語の続きを保存します。冒険の記録を選んでください。"};
 if (lang=="es") return {"Niño", "¿Dónde está el niño?", "Guarda la partida. ¿Deseas continuar la aventura después de explorar la región? Selección de menú."};
 if (lang=="zh") return {"向导", "你好，欢迎来到这个村庄。", "保存游戏进度，读取上一次冒险记录。请选择你想探索的地图和前进方向。"};
 if (lang=="tw") return {"嚮導", "你好，歡迎來到這個村莊。", "儲存遊戲進度，讀取上一次冒險紀錄。請選擇你想探索的地圖和前進方向。"};
 if (lang=="utf") return {"旅人", "你好。こんにちは。", "メニューの説明、繁體中文與简体中文、¿Dónde está el menú? 游戲存檔。"};
 throw std::runtime_error("language");
}
int main(int argc,char** argv){
 if(argc<4) return 2;
 std::string op=argv[1], base=argv[2], code=argv[3];
 auto filename=[&](const char*k){return (fs::path(base)/k).string();};
 auto encoding=(code=="65001" ? std::string("UTF-8") : ReaderUtil::CodepageToEncoding(std::stoi(code)));
 if(op=="ini"){std::ifstream f(filename("RPG_RT.ini"),std::ios::binary);std::cout<<ReaderUtil::GetEncoding(f)<<"\n";return 0;}
 if(op=="read" || op=="guess") {
   auto db=LDB_Reader::Load(filename("RPG_RT.ldb"),op=="guess"?"":encoding);
   if(!db) return 3;
   if(op=="guess"){
    auto choices=ReaderUtil::DetectEncodings(*db); for(auto &s:choices) std::cout<<s<<' '; std::cout<<'\n';return choices.empty();
   }
   auto tree=LMT_Reader::Load(filename("RPG_RT.lmt"),encoding);
   auto map=LMU_Reader::Load(filename("Map0001.lmu"),encoding);
   if(!tree || !map || db->actors.size()!=1 || map->events.size()!=1 || map->events[0].pages.size()!=1 || map->events[0].pages[0].event_commands.empty())return 4;
   std::cout<<db->system.ldb_id<<'\t'<<std::string(db->actors[0].name)<<'\t'<<std::string(map->events[0].pages[0].event_commands[0].string)<<'\n';
   return 0;
 }
 if(op!="make"||argc<7) return 2;
 const auto lang=sample(argv[4]); const bool rm3=std::string(argv[5])=="2003"; const auto hint=std::string(argv[6]); fs::create_directories(base);
 Database db; db.system.ldb_id=rm3?2003:2000;
 auto &t=db.terms; const auto menu=DBString(lang.menu);
 for(auto field:{&t.menu_save,&t.menu_quit,&t.new_game,&t.load_game,&t.exit_game,&t.status,&t.row,&t.order,&t.wait_on,&t.wait_off,&t.level,&t.health_points,&t.spirit_points,&t.normal_status,&t.sp_cost,&t.attack,&t.defense,&t.spirit,&t.agility,&t.weapon,&t.shield,&t.armor,&t.helmet,&t.accessory,&t.save_game_message,&t.load_game_message,&t.exit_game_message,&t.file,&t.yes,&t.no}) *field=menu;
 db.actors.emplace_back(); db.actors[0].ID=1; db.actors[0].name=DBString(lang.actor);
 auto version=rm3 ? EngineVersion::e2k3 : EngineVersion::e2k;
 TreeMap tree; auto& r=tree.maps.emplace_back(); r.ID=0;r.type=0;r.name=DBString("Demo");
 auto& mi=tree.maps.emplace_back();mi.ID=1;mi.type=1;mi.name=DBString("Map");tree.tree_order={0,1};tree.active_node=1;tree.start.party_map_id=1;
 Map map; map.width=20;map.height=15;map.lower_layer.resize(300,5000);map.upper_layer.resize(300,10000);
 auto& ev=map.events.emplace_back(); ev.ID=1;ev.name=DBString("Event");auto& page=ev.pages.emplace_back();page.ID=1;
 auto& msg=page.event_commands.emplace_back();msg.code=10110;msg.string=DBString(lang.message);
 page.event_commands.emplace_back().code=10;
 if(!LDB_Reader::Save(filename("RPG_RT.ldb"),db,encoding) || !LMT_Reader::Save(filename("RPG_RT.lmt"),tree,version,encoding) || !LMU_Reader::Save(filename("Map0001.lmu"),map,version,encoding))return 5;
 std::ofstream ini(filename("RPG_RT.ini"),std::ios::binary);ini<<"[RPG_RT]\r\nGameTitle=Synthetic encoding check\r\nFullPackageFlag=1\r\n";
 if(hint!="-") ini<<"[EasyRPG]\r\nEncoding="<<hint<<"\r\n";return !ini;
}
