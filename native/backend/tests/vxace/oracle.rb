# Independent Ruby Marshal 4.8 interchange fixture. Do not load any real game.
# ruby oracle.rb generate|verify BASE [0|1|2] -- BASE must hold only these fixtures.
require 'zlib'
module RPG
  %i[Item Enemy MapInfo System CommonEvent EventCommand MoveRoute MoveCommand].each { |n| const_set(n, Class.new) }
  System.const_set(:Terms, Class.new)
  # Native-like packed RGSS data; no real game class or script is loaded.
  class PackedTable
    def initialize(bytes); @bytes=bytes; end
    def _dump(_depth); @bytes; end
    def self._load(bytes); new(bytes); end
  end
end
def object(type, fields)
  type.new.tap { |o| fields.each { |k,v| o.instance_variable_set("@#{k}",v) } }
end
def prop(o,k); o.instance_variable_get("@#{k}"); end
def check(v); raise "VX Ace fixture mismatch at #{caller(1,1).first}" unless v; end
def same(a,b); check(a.equal?(b)); end
def diff(a,b); check(!a.equal?(b)); end
op,root,round=ARGV
data=File.join(root,'Data')
abort 'Expected temporary synthetic Data directory' unless File.directory?(data)
path=->(s){File.join(data,s+'.rvdata2')}
if op=='generate'
  abort 'Expected an empty synthetic Data directory' unless Dir.empty?(data)
  t='発言'.dup; params=[t]; move=object(RPG::MoveCommand,{code:1,parameters:[t]}); route=object(RPG::MoveRoute,{list:[move]})
  event=->(c,p){object(RPG::EventCommand,{code:c,indent:0,parameters:p})}
  echo='薬'.dup;note=" <図鑑説明:第一行> \r\n<数値:31>\r\n<図鑑説明:>\r\n<図鑑説明:第二行>\r\n備考";
  game_title='試験'; coin='金'; term=object(RPG::System::Terms,{basic:['レベル'],params:[],etypes:[],commands:['戦う'],custom:['旧形式追加語']});
  packed=RPG::PackedTable.new("\x01\x00\xff".b);large=(0...134).map{|k|[k]}; largeref=large.last
  source=<<~'SOURCE'
    # encoding: UTF-8
    module Vocab
      Notice = "元の言葉 %s"  # original marker
      Other = '日本語'
      Number = 5
      Dynamic = "動的#{name}"
      Literal = '固定'
      def self.method; "not an owner"; end
    end
    OUTSIDE = "外の定数"
  SOURCE
  blob=Zlib.deflate(source)
  objs={
    'MapInfos'=>{1=>object(RPG::MapInfo,{name:'見本'})},
    'Items'=>[nil,object(RPG::Item,{name:echo,description:'少し回復',resource_key:echo,protected_symbol: :held,packed:packed,packed_ref:packed,large:large,large_ref:largeref})],
    'Enemies'=>[nil,object(RPG::Enemy,{name:'敵',note:note,logic_note:note})],
    'System'=>object(RPG::System,{game_title:game_title,currency_unit:coin,terms:term,script_currency:coin,elements:['','火'],skill_types:['魔法'],weaponTypes:['剣']}),
    'CommonEvents'=>[nil,object(RPG::CommonEvent,{list:[event[401,params],event[0,[]],event[401,params],event[0,[]],event[108,params],event[355,params],event[205,[route,move]]],debug:params})],
    'Scripts'=>[[1,'Other',Zlib.deflate("# untouched\n")],[2,'Vocab',blob],[3,'PluginAlias',blob]]
  }
  objs.each{|k,v| File.binwrite(path[k],Marshal.dump(v))};File.write(File.join(root,'SYNTHETIC_VXACE_FIXTURE'),'1')
elsif op=='verify'
  abort 'Not a generated fixture' unless File.read(File.join(root,'SYNTHETIC_VXACE_FIXTURE'))=='1'
  load_db=->(k){Marshal.load(File.binread(path[k]))}
  i=load_db['Items'][1]; check(i.is_a?(RPG::Item)); check(prop(i,:name)==({'0'=>'薬','1'=>'药品','2'=>'新药'}.fetch(round)));check(prop(i,:resource_key)=='薬');diff(prop(i,:name),prop(i,:resource_key));check(prop(i,:name).encoding==Encoding::UTF_8)
  same(prop(i,:packed),prop(i,:packed_ref));same(prop(i,:large).last,prop(i,:large_ref));check(prop(prop(i,:packed),:bytes)=="\x01\x00\xff".b);check(prop(i,:protected_symbol)==:held)
  e=load_db['Enemies'][1];first,second=(round=='0' ? ['第一行','第二行'] : ['一行译文','二行译文']);check(prop(e,:note)==" <図鑑説明:#{first}> \r\n<数値:31>\r\n<図鑑説明:>\r\n<図鑑説明:#{second}>\r\n備考");check(prop(e,:logic_note).include?('第一行'));diff(prop(e,:logic_note),prop(e,:note))
  sys=load_db['System'];check(prop(sys,:currency_unit)==(round=='0' ? '金' : '金币'));check(prop(sys,:script_currency)=='金');check(prop(prop(sys,:terms),:basic)[0]==(round=='0' ? 'レベル' : '等级'))
  ce=load_db['CommonEvents'][1]; lst=prop(ce,:list);p=lst.map{|c|prop(c,:parameters)};check(p[0]==[round=='0' ? '発言' : '台词甲']);check(p[2]==[round=='0' ? '発言' : '台词乙']);check(p[4]==['発言'])
  diff(p[0],p[2]);diff(p[0],p[4]);diff(p[2],p[4]);same(p[4],p[5]);same(p[4],prop(ce,:debug));route,move=p[6];same(prop(route,:list)[0],move);same(prop(move,:parameters)[0],p[4][0]);check(p[0][0].encoding==Encoding::UTF_8)
  sc=load_db['Scripts'];check(Zlib.inflate(sc[0][2])=="# untouched\n");code=Zlib.inflate(sc[1][2]).force_encoding('UTF-8')
  check(code.include?(round=='0' ? 'Notice = "元の言葉 %s"  # original marker' : 'Notice = "提示 %s \#{tag}"  # original marker'));check(code.include?("Other = '日本語'"));check(code.include?('Dynamic = "動的#{name}"'));check(code.include?('OUTSIDE = "外の定数"'))
  orig=Zlib.inflate(sc[2][2]).force_encoding('UTF-8');check(orig.include?('元の言葉 %s'));check(code.sub('提示 %s \#{tag}','元の言葉 %s')==orig);diff(sc[1][2],sc[2][2])
  puts "MRI round #{round}: types, values, encodings, tag bytes, source ranges and object identities verified"
else
  abort 'Expected generate or verify'
end
