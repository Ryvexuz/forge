// Thin, exception-safe C ABI bridge over OpenCASCADE Technology (OCCT 8.0.2).
// Every extern "C" function catches Standard_Failure, std::exception, and (...)
// into a thread-local error buffer so zero C++ exceptions unwind across FFI.

#include <Bnd_Box.hxx>
#include <BRepAdaptor_Curve.hxx>
#include <BRepAdaptor_Surface.hxx>
#include <BRepAlgoAPI_Common.hxx>
#include <BRepAlgoAPI_Cut.hxx>
#include <BRepAlgoAPI_Fuse.hxx>
#include <BRepBndLib.hxx>
#include <BRepBuilderAPI_MakeEdge.hxx>
#include <BRepBuilderAPI_MakeFace.hxx>
#include <BRepBuilderAPI_MakeWire.hxx>
#include <BRepBuilderAPI_Transform.hxx>
#include <BRepCheck_Analyzer.hxx>
#include <BRepClass3d_SolidClassifier.hxx>
#include <BRepFilletAPI_MakeChamfer.hxx>
#include <BRepFilletAPI_MakeFillet.hxx>
#include <BRepGProp.hxx>
#include <BRepLib.hxx>
#include <BRepMesh_IncrementalMesh.hxx>
#include <BRepPrimAPI_MakeBox.hxx>
#include <BRepPrimAPI_MakeCylinder.hxx>
#include <BRepPrimAPI_MakePrism.hxx>
#include <BRepPrimAPI_MakeRevol.hxx>
#include <BRepPrimAPI_MakeSphere.hxx>
#include <BRepTools.hxx>
#include <BRepTools_WireExplorer.hxx>
#include <BRep_Tool.hxx>
#include <DESTEP_Parameters.hxx>
#include <GC_MakeArcOfCircle.hxx>
#include <GCPnts_QuasiUniformDeflection.hxx>
#include <GProp_GProps.hxx>
#include <GeomAbs_CurveType.hxx>
#include <GeomAbs_SurfaceType.hxx>
#include <IFSelect_ReturnStatus.hxx>
#include <IMeshTools_Parameters.hxx>
#include <Interface_Static.hxx>
#include <Message.hxx>
#include <Message_Gravity.hxx>
#include <Message_Messenger.hxx>
#include <Message_Printer.hxx>
#include <NCollection_IndexedDataMap.hxx>
#include <NCollection_IndexedMap.hxx>
#include <NCollection_List.hxx>
#include <NCollection_Sequence.hxx>
#include <OSD.hxx>
#include <Poly_Triangulation.hxx>
#include <Precision.hxx>
#include <STEPControl_Controller.hxx>
#include <STEPControl_Reader.hxx>
#include <STEPControl_StepModelType.hxx>
#include <STEPControl_Writer.hxx>
#include <ShapeFix_Face.hxx>
#include <Standard_Failure.hxx>
#include <Standard_Version.hxx>
#include <TCollection_AsciiString.hxx>
#include <TopAbs_ShapeEnum.hxx>
#include <TopExp.hxx>
#include <TopExp_Explorer.hxx>
#include <TopLoc_Location.hxx>
#include <TopTools_ShapeMapHasher.hxx>
#include <TopoDS.hxx>
#include <TopoDS_Edge.hxx>
#include <TopoDS_Face.hxx>
#include <TopoDS_Shape.hxx>
#include <TopoDS_Solid.hxx>
#include <TopoDS_Wire.hxx>
#include <UnitsMethods_LengthUnit.hxx>
#include <gp_Ax1.hxx>
#include <gp_Ax2.hxx>
#include <gp_Ax3.hxx>
#include <gp_Circ.hxx>
#include <gp_Cone.hxx>
#include <gp_Cylinder.hxx>
#include <gp_Dir.hxx>
#include <gp_Pln.hxx>
#include <gp_Pnt.hxx>
#include <gp_Sphere.hxx>
#include <gp_Torus.hxx>
#include <gp_Trsf.hxx>
#include <gp_Vec.hxx>

#include <algorithm>
#include <cctype>
#include <cmath>
#include <cstddef>
#include <cstdint>
#include <cstdlib>
#include <cstring>
#include <exception>
#include <mutex>
#include <sstream>
#include <string>
#include <unordered_map>
#include <vector>

#if defined(_WIN32)
#define BSW_EXPORT extern "C" __declspec(dllexport)
#else
#define BSW_EXPORT extern "C" __attribute__((visibility("default")))
#endif

struct BswOcctShape {
  TopoDS_Shape shape;
};

struct BswOcctMesh {
  std::vector<double> vertices;   // 3 * num_vertices
  std::vector<double> normals;    // 3 * num_vertices
  std::vector<uint32_t> indices;  // 3 * num_triangles
  std::vector<uint32_t> face_ids; // num_triangles
  uint32_t face_count = 0;
};

struct BswOcctByteBuf {
  std::string data;
};

struct BswOcctSeg2D {
  int32_t kind;  // 0 = Line(p0->p1), 1 = Arc3Pt(p0->p1->p2), 2 = Circle(center=p0, radius=x1)
  double x0;
  double y0;
  double x1;
  double y1;
  double x2;
  double y2;
};

struct BswOcctEdgeRecord {
  uint32_t edge_id;
  int32_t curve_kind;  // 0 = Line, 1 = Circle, 2 = Polyline
  int32_t is_seam;
  int32_t is_full_circle;
  double length_mm;
  double midpoint[3];
  double geom[12];  // Line: p0[3], p1[3]; Circle: center[3], normal[3], x_axis[3], r, u0, u1
  uint32_t poly_offset;
  uint32_t poly_len;
  uint32_t adj_face_offset;
  uint32_t adj_face_len;
};

struct BswOcctEdgeList {
  std::vector<BswOcctEdgeRecord> edges;
  std::vector<double> poly_points;
  std::vector<uint32_t> adj_faces;
};

struct BswOcctFaceRecord {
  uint32_t face_id;
  int32_t surface_kind;  // 0=Plane, 1=Cylinder, 2=Cone, 3=Sphere, 4=Torus, 5=Other
  int32_t is_internal;
  double area_mm2;
  double bbox_min[3];
  double bbox_max[3];
  double u_bounds[2];
  double v_bounds[2];
  double geom[8];
};

struct BswOcctFaceList {
  std::vector<BswOcctFaceRecord> faces;
};

namespace {

thread_local std::string g_last_error;
thread_local std::string g_last_diag;

std::once_flag g_init_once;
int32_t g_init_status = -1;
std::string g_init_error;
std::mutex g_step_mutex;

void set_error(const std::string& msg) {
  g_last_error = msg;
}

void clear_error() {
  g_last_error.clear();
}

void append_diag(const std::string& msg) {
  constexpr size_t kMaxDiagBytes = 8192;
  if (g_last_diag.size() >= kMaxDiagBytes) {
    return;
  }
  if (!g_last_diag.empty()) {
    g_last_diag.push_back('\n');
  }
  const size_t avail = kMaxDiagBytes - g_last_diag.size();
  g_last_diag.append(msg.substr(0, avail));
}

class BswMessagePrinter final : public Message_Printer {
 public:
  BswMessagePrinter() {
    SetTraceLevel(Message_Warning);
  }

 protected:
  void send(const TCollection_AsciiString& theString,
            const Message_Gravity theGravity) const override {
    if (theGravity >= Message_Warning && !theString.IsEmpty()) {
      append_diag(theString.ToCString());
    }
  }
};

void set_process_env(const char* name, const std::string& value) {
#if defined(_WIN32)
  _putenv_s(name, value.c_str());
#else
  setenv(name, value.c_str(), 1);
#endif
}

template <typename Ret, typename Fn>
Ret ffi_guard(Ret err_val, Fn&& fn) noexcept {
  clear_error();
  try {
    return fn();
  } catch (const Standard_Failure& ex) {
    const char* etype = ex.ExceptionType() ? ex.ExceptionType() : "Standard_Failure";
    const char* msg = ex.what() ? ex.what() : "";
    set_error(std::string(etype) + ": " + msg);
    return err_val;
  } catch (const std::exception& ex) {
    const char* msg = ex.what() ? ex.what() : "";
    set_error(std::string("std::exception: ") + msg);
    return err_val;
  } catch (...) {
    set_error("unknown C++ exception in OCCT bridge");
    return err_val;
  }
}

std::string join_path(const std::string& base, const char* child) {
  if (base.empty()) {
    return std::string(child);
  }
  const char last = base.back();
  if (last == '/' || last == '\\') {
    return base + child;
  }
#if defined(_WIN32)
  return base + "\\" + child;
#else
  return base + "/" + child;
#endif
}

bool is_finite_pos(double v) {
  return std::isfinite(v) && v > 0.0;
}

bool is_finite_vec3(double x, double y, double z) {
  return std::isfinite(x) && std::isfinite(y) && std::isfinite(z);
}

std::string upper_ascii(const char* s) {
  if (!s) {
    return "";
  }
  std::string out(s);
  for (char& ch : out) {
    ch = static_cast<char>(std::toupper(static_cast<unsigned char>(ch)));
  }
  return out;
}

bool check_closed_solid_shape(const TopoDS_Shape& shape, std::string& reason) {
  if (shape.IsNull()) {
    reason = "shape is null";
    return false;
  }
  TopExp_Explorer solid_ex(shape, TopAbs_SOLID);
  if (!solid_ex.More()) {
    reason = "shape contains no solid";
    return false;
  }
  TopExp_Explorer free_face_ex(shape, TopAbs_FACE, TopAbs_SOLID);
  if (free_face_ex.More()) {
    reason = "shape contains faces outside any solid";
    return false;
  }
  for (TopExp_Explorer sh_ex(shape, TopAbs_SHELL); sh_ex.More(); sh_ex.Next()) {
    if (!BRep_Tool::IsClosed(sh_ex.Current())) {
      reason = "shape contains an open shell";
      return false;
    }
  }
  BRepCheck_Analyzer analyzer(shape);
  if (!analyzer.IsValid()) {
    reason = "BRepCheck_Analyzer::IsValid() returned false";
    return false;
  }
  return true;
}

template <typename Algo>
BswOcctShape* run_boolean_op(const BswOcctShape* a,
                             const BswOcctShape* b,
                             int32_t run_parallel,
                             const char* op_name) {
  if (!a || !b || a->shape.IsNull() || b->shape.IsNull()) {
    set_error(std::string(op_name) + ": null input shape");
    return nullptr;
  }
  Algo op;
  NCollection_List<TopoDS_Shape> args;
  NCollection_List<TopoDS_Shape> tools;
  args.Append(a->shape);
  tools.Append(b->shape);
  op.SetArguments(args);
  op.SetTools(tools);
  op.SetRunParallel(run_parallel != 0);
  op.SetNonDestructive(true);
  op.Build();

  if (!op.IsDone() || op.HasErrors() || op.Shape().IsNull()) {
    std::ostringstream oss;
    oss << op_name << " failed";
    if (op.HasErrors()) {
      oss << ": ";
      op.DumpErrors(oss);
    }
    set_error(oss.str());
    return nullptr;
  }
  TopoDS_Shape res = op.Shape();
  BRepCheck_Analyzer analyzer(res);
  if (!analyzer.IsValid()) {
    set_error(std::string(op_name) + " produced invalid B-rep per BRepCheck_Analyzer");
    return nullptr;
  }
  return new BswOcctShape{res};
}

bool find_edge_by_midpoint(const TopoDS_Shape& shape,
                           double mx,
                           double my,
                           double mz,
                           double tol,
                           TopoDS_Edge& out_edge) {
  if (!is_finite_vec3(mx, my, mz) || !is_finite_pos(tol)) {
    set_error("invalid midpoint or tolerance");
    return false;
  }
  NCollection_IndexedMap<TopoDS_Shape, TopTools_ShapeMapHasher> edge_map;
  TopExp::MapShapes(shape, TopAbs_EDGE, edge_map);

  const gp_Pnt target(mx, my, mz);
  double best_dist = tol;
  bool found = false;
  int match_count = 0;

  for (int i = 1; i <= edge_map.Extent(); ++i) {
    const TopoDS_Edge& edge = TopoDS::Edge(edge_map(i));
    if (BRep_Tool::Degenerated(edge)) {
      continue;
    }
    BRepAdaptor_Curve curve(edge);
    const double u0 = curve.FirstParameter();
    const double u1 = curve.LastParameter();
    if (!std::isfinite(u0) || !std::isfinite(u1)) {
      continue;
    }
    const gp_Pnt mid = curve.Value(0.5 * (u0 + u1));
    const double d = mid.Distance(target);
    if (d <= tol) {
      ++match_count;
      if (!found || d < best_dist) {
        best_dist = d;
        out_edge = edge;
        found = true;
      }
    }
  }

  if (!found) {
    set_error("no edge midpoint matched within tolerance");
    return false;
  }
  if (match_count > 1) {
    set_error("ambiguous midpoint matched multiple edges within tolerance");
    return false;
  }
  return true;
}

struct CellKey {
  int64_t x;
  int64_t y;
  int64_t z;

  bool operator==(const CellKey& o) const noexcept {
    return x == o.x && y == o.y && z == o.z;
  }
};

struct CellKeyHash {
  size_t operator()(const CellKey& k) const noexcept {
    uint64_t h = static_cast<uint64_t>(k.x) * 73856093ULL;
    h ^= static_cast<uint64_t>(k.y) * 19349663ULL;
    h ^= static_cast<uint64_t>(k.z) * 83492791ULL;
    return static_cast<size_t>(h ^ (h >> 32));
  }
};

class VertexWelder {
 public:
  explicit VertexWelder(double tol)
      : tol_(std::max(tol, 1e-12)),
        tol_sq_(tol_ * tol_),
        inv_cell_(1.0 / std::max(tol_, 1e-9)) {}

  uint32_t insert(double x, double y, double z) {
    const int64_t cx = static_cast<int64_t>(std::llround(x * inv_cell_));
    const int64_t cy = static_cast<int64_t>(std::llround(y * inv_cell_));
    const int64_t cz = static_cast<int64_t>(std::llround(z * inv_cell_));

    for (int64_t dx = -1; dx <= 1; ++dx) {
      for (int64_t dy = -1; dy <= 1; ++dy) {
        for (int64_t dz = -1; dz <= 1; ++dz) {
          const auto it = grid_.find(CellKey{cx + dx, cy + dy, cz + dz});
          if (it == grid_.end()) {
            continue;
          }
          for (uint32_t idx : it->second) {
            const size_t base = static_cast<size_t>(idx) * 3;
            const double ddx = positions_[base] - x;
            const double ddy = positions_[base + 1] - y;
            const double ddz = positions_[base + 2] - z;
            if (ddx * ddx + ddy * ddy + ddz * ddz <= tol_sq_) {
              return idx;
            }
          }
        }
      }
    }

    const uint32_t new_idx = static_cast<uint32_t>(positions_.size() / 3);
    positions_.push_back(x);
    positions_.push_back(y);
    positions_.push_back(z);
    grid_[CellKey{cx, cy, cz}].push_back(new_idx);
    return new_idx;
  }

  std::vector<double>& positions() { return positions_; }

 private:
  double tol_;
  double tol_sq_;
  double inv_cell_;
  std::vector<double> positions_;
  std::unordered_map<CellKey, std::vector<uint32_t>, CellKeyHash> grid_;
};

}  // namespace

BSW_EXPORT int32_t bsw_occt_init(const char* resource_dir) {
  return ffi_guard<int32_t>(-1, [&]() -> int32_t {
    if (!resource_dir || resource_dir[0] == '\0') {
      set_error("bsw_occt_init: resource_dir must be non-empty");
      return -1;
    }
    const std::string res_str(resource_dir);
    std::call_once(g_init_once, [&]() {
      try {
        OSD::SetSignal(false);
        const occ::handle<Message_Messenger>& msgr = Message::DefaultMessenger();
        msgr->ChangePrinters().Clear();
        msgr->AddPrinter(new BswMessagePrinter());

        set_process_env("CSF_LANGUAGE", "us");
        set_process_env("CSF_SHMessage", join_path(res_str, "SHMessage"));
        set_process_env("CSF_XSMessage", join_path(res_str, "XSMessage"));
        set_process_env("CSF_TObjMessage", join_path(res_str, "TObj"));
        const std::string std_res = join_path(res_str, "StdResource");
        set_process_env("CSF_StandardDefaults", std_res);
        set_process_env("CSF_PluginDefaults", std_res);
        set_process_env("CSF_XCAFDefaults", std_res);
        set_process_env("CSF_TObjDefaults", std_res);
        set_process_env("CSF_StandardLiteDefaults", std_res);
        const std::string xstep_res = join_path(res_str, "XSTEPResource");
        set_process_env("CSF_STEPDefaults", xstep_res);
        set_process_env("CSF_IGESDefaults", xstep_res);
        set_process_env("CSF_XmlOcafResource", join_path(res_str, "XmlOcafResource"));
        set_process_env("CSF_MIGRATION_TYPES", join_path(std_res, "MigrationSheet.txt"));

        STEPControl_Controller::Init();
        Interface_Static::SetCVal("xstep.cascade.unit", "MM");
        Interface_Static::SetCVal("write.step.unit", "MM");
        Interface_Static::SetCVal("write.step.schema", "AP214IS");
        g_init_status = 0;
      } catch (const Standard_Failure& ex) {
        g_init_error = ex.what() ? ex.what() : "OCCT init Standard_Failure";
        g_init_status = -1;
      } catch (const std::exception& ex) {
        g_init_error = ex.what() ? ex.what() : "OCCT init std::exception";
        g_init_status = -1;
      } catch (...) {
        g_init_error = "OCCT init unknown exception";
        g_init_status = -1;
      }
    });
    if (g_init_status != 0) {
      set_error(g_init_error);
    }
    return g_init_status;
  });
}

BSW_EXPORT const char* bsw_occt_last_error() {
  return g_last_error.c_str();
}

BSW_EXPORT const char* bsw_occt_last_diagnostics() {
  return g_last_diag.c_str();
}

BSW_EXPORT void bsw_occt_clear_diagnostics() {
  g_last_diag.clear();
}

BSW_EXPORT const char* bsw_occt_version(int32_t* major, int32_t* minor, int32_t* maint) {
  if (major) {
    *major = OCC_VERSION_MAJOR;
  }
  if (minor) {
    *minor = OCC_VERSION_MINOR;
  }
  if (maint) {
    *maint = OCC_VERSION_MAINTENANCE;
  }
  return OCC_VERSION_COMPLETE;
}

BSW_EXPORT void bsw_occt_shape_free(BswOcctShape* s) {
  try {
    delete s;
  } catch (...) {
  }
}

BSW_EXPORT BswOcctShape* bsw_occt_shape_clone(const BswOcctShape* s) {
  return ffi_guard<BswOcctShape*>(nullptr, [&]() -> BswOcctShape* {
    if (!s || s->shape.IsNull()) {
      set_error("bsw_occt_shape_clone: null shape");
      return nullptr;
    }
    return new BswOcctShape{s->shape};
  });
}

BSW_EXPORT int32_t bsw_occt_shape_is_valid(const BswOcctShape* s) {
  return ffi_guard<int32_t>(-1, [&]() -> int32_t {
    if (!s || s->shape.IsNull()) {
      set_error("bsw_occt_shape_is_valid: null shape");
      return -1;
    }
    BRepCheck_Analyzer analyzer(s->shape);
    return analyzer.IsValid() ? 1 : 0;
  });
}

BSW_EXPORT int32_t bsw_occt_shape_counts(const BswOcctShape* s,
                                         uint32_t* solids,
                                         uint32_t* shells,
                                         uint32_t* faces,
                                         uint32_t* edges,
                                         uint32_t* vertices,
                                         int32_t* is_closed_solid) {
  return ffi_guard<int32_t>(-1, [&]() -> int32_t {
    if (!s || s->shape.IsNull()) {
      set_error("bsw_occt_shape_counts: null shape");
      return -1;
    }
    auto count_kind = [&](TopAbs_ShapeEnum kind) -> uint32_t {
      NCollection_IndexedMap<TopoDS_Shape, TopTools_ShapeMapHasher> map;
      TopExp::MapShapes(s->shape, kind, map);
      return static_cast<uint32_t>(map.Extent());
    };
    if (solids) {
      *solids = count_kind(TopAbs_SOLID);
    }
    if (shells) {
      *shells = count_kind(TopAbs_SHELL);
    }
    if (faces) {
      *faces = count_kind(TopAbs_FACE);
    }
    if (edges) {
      *edges = count_kind(TopAbs_EDGE);
    }
    if (vertices) {
      *vertices = count_kind(TopAbs_VERTEX);
    }
    if (is_closed_solid) {
      std::string dummy;
      *is_closed_solid = check_closed_solid_shape(s->shape, dummy) ? 1 : 0;
    }
    return 0;
  });
}

BSW_EXPORT int32_t bsw_occt_shape_mass_props(const BswOcctShape* s,
                                             double* out_volume,
                                             double* out_area,
                                             double* out_bbox_6) {
  return ffi_guard<int32_t>(-1, [&]() -> int32_t {
    if (!s || s->shape.IsNull()) {
      set_error("bsw_occt_shape_mass_props: null shape");
      return -1;
    }
    if (out_volume) {
      GProp_GProps vprops;
      BRepGProp::VolumeProperties(s->shape, vprops, 1e-7, false, true);
      const double vol = vprops.Mass();
      if (!std::isfinite(vol)) {
        set_error("non-finite volume computed");
        return -1;
      }
      *out_volume = vol;
    }
    if (out_area) {
      GProp_GProps sprops;
      BRepGProp::SurfaceProperties(s->shape, sprops, 1e-7, true);
      const double area = sprops.Mass();
      if (!std::isfinite(area)) {
        set_error("non-finite surface area computed");
        return -1;
      }
      *out_area = area;
    }
    if (out_bbox_6) {
      Bnd_Box box;
      BRepBndLib::AddOptimal(s->shape, box, false, false);
      if (box.IsVoid()) {
        set_error("void bounding box");
        return -1;
      }
      double xmin = 0.0, ymin = 0.0, zmin = 0.0;
      double xmax = 0.0, ymax = 0.0, zmax = 0.0;
      box.Get(xmin, ymin, zmin, xmax, ymax, zmax);
      if (!is_finite_vec3(xmin, ymin, zmin) || !is_finite_vec3(xmax, ymax, zmax)) {
        set_error("non-finite bounding box");
        return -1;
      }
      out_bbox_6[0] = xmin;
      out_bbox_6[1] = ymin;
      out_bbox_6[2] = zmin;
      out_bbox_6[3] = xmax;
      out_bbox_6[4] = ymax;
      out_bbox_6[5] = zmax;
    }
    return 0;
  });
}

BSW_EXPORT BswOcctShape* bsw_occt_make_box(double dx, double dy, double dz) {
  return ffi_guard<BswOcctShape*>(nullptr, [&]() -> BswOcctShape* {
    if (!is_finite_pos(dx) || !is_finite_pos(dy) || !is_finite_pos(dz)) {
      set_error("bsw_occt_make_box: dimensions must be positive and finite");
      return nullptr;
    }
    BRepPrimAPI_MakeBox maker(dx, dy, dz);
    maker.Build();
    if (!maker.IsDone() || maker.Shape().IsNull()) {
      set_error("BRepPrimAPI_MakeBox failed");
      return nullptr;
    }
    return new BswOcctShape{maker.Shape()};
  });
}

BSW_EXPORT BswOcctShape* bsw_occt_make_box_at(double ox,
                                              double oy,
                                              double oz,
                                              double dx,
                                              double dy,
                                              double dz) {
  return ffi_guard<BswOcctShape*>(nullptr, [&]() -> BswOcctShape* {
    if (!is_finite_vec3(ox, oy, oz) || !is_finite_pos(dx) || !is_finite_pos(dy) ||
        !is_finite_pos(dz)) {
      set_error("bsw_occt_make_box_at: invalid origin or dimensions");
      return nullptr;
    }
    BRepPrimAPI_MakeBox maker(gp_Pnt(ox, oy, oz), dx, dy, dz);
    maker.Build();
    if (!maker.IsDone() || maker.Shape().IsNull()) {
      set_error("BRepPrimAPI_MakeBox failed");
      return nullptr;
    }
    return new BswOcctShape{maker.Shape()};
  });
}

BSW_EXPORT BswOcctShape* bsw_occt_make_cylinder(double ox,
                                                double oy,
                                                double oz,
                                                double ax,
                                                double ay,
                                                double az,
                                                double radius,
                                                double height) {
  return ffi_guard<BswOcctShape*>(nullptr, [&]() -> BswOcctShape* {
    if (!is_finite_vec3(ox, oy, oz) || !is_finite_vec3(ax, ay, az) ||
        !is_finite_pos(radius) || !is_finite_pos(height)) {
      set_error("bsw_occt_make_cylinder: invalid parameters");
      return nullptr;
    }
    const gp_Vec dir_vec(ax, ay, az);
    if (dir_vec.Magnitude() <= Precision::Confusion()) {
      set_error("bsw_occt_make_cylinder: axis vector has zero length");
      return nullptr;
    }
    const gp_Ax2 axes(gp_Pnt(ox, oy, oz), gp_Dir(dir_vec));
    BRepPrimAPI_MakeCylinder maker(axes, radius, height);
    maker.Build();
    if (!maker.IsDone() || maker.Shape().IsNull()) {
      set_error("BRepPrimAPI_MakeCylinder failed");
      return nullptr;
    }
    return new BswOcctShape{maker.Shape()};
  });
}

BSW_EXPORT BswOcctShape* bsw_occt_make_sphere(double cx,
                                              double cy,
                                              double cz,
                                              double radius) {
  return ffi_guard<BswOcctShape*>(nullptr, [&]() -> BswOcctShape* {
    if (!is_finite_vec3(cx, cy, cz) || !is_finite_pos(radius)) {
      set_error("bsw_occt_make_sphere: invalid center or radius");
      return nullptr;
    }
    BRepPrimAPI_MakeSphere maker(gp_Pnt(cx, cy, cz), radius);
    maker.Build();
    if (!maker.IsDone() || maker.Shape().IsNull()) {
      set_error("BRepPrimAPI_MakeSphere failed");
      return nullptr;
    }
    return new BswOcctShape{maker.Shape()};
  });
}

BSW_EXPORT BswOcctShape* bsw_occt_boolean_cut(const BswOcctShape* a,
                                              const BswOcctShape* b,
                                              int32_t run_parallel) {
  return ffi_guard<BswOcctShape*>(nullptr, [&]() -> BswOcctShape* {
    return run_boolean_op<BRepAlgoAPI_Cut>(a, b, run_parallel, "BRepAlgoAPI_Cut");
  });
}

BSW_EXPORT BswOcctShape* bsw_occt_boolean_fuse(const BswOcctShape* a,
                                               const BswOcctShape* b,
                                               int32_t run_parallel) {
  return ffi_guard<BswOcctShape*>(nullptr, [&]() -> BswOcctShape* {
    return run_boolean_op<BRepAlgoAPI_Fuse>(a, b, run_parallel, "BRepAlgoAPI_Fuse");
  });
}

BSW_EXPORT BswOcctShape* bsw_occt_boolean_common(const BswOcctShape* a,
                                                 const BswOcctShape* b,
                                                 int32_t run_parallel) {
  return ffi_guard<BswOcctShape*>(nullptr, [&]() -> BswOcctShape* {
    return run_boolean_op<BRepAlgoAPI_Common>(a, b, run_parallel, "BRepAlgoAPI_Common");
  });
}

BSW_EXPORT BswOcctShape* bsw_occt_fillet_all_edges(const BswOcctShape* s, double radius) {
  return ffi_guard<BswOcctShape*>(nullptr, [&]() -> BswOcctShape* {
    if (!s || s->shape.IsNull()) {
      set_error("bsw_occt_fillet_all_edges: null shape");
      return nullptr;
    }
    if (!is_finite_pos(radius)) {
      set_error("bsw_occt_fillet_all_edges: radius must be positive and finite");
      return nullptr;
    }
    BRepFilletAPI_MakeFillet fillet(s->shape);
    NCollection_IndexedMap<TopoDS_Shape, TopTools_ShapeMapHasher> edge_map;
    TopExp::MapShapes(s->shape, TopAbs_EDGE, edge_map);
    int added = 0;
    for (int i = 1; i <= edge_map.Extent(); ++i) {
      const TopoDS_Edge& edge = TopoDS::Edge(edge_map(i));
      if (!BRep_Tool::Degenerated(edge)) {
        fillet.Add(radius, edge);
        ++added;
      }
    }
    if (added == 0) {
      set_error("bsw_occt_fillet_all_edges: shape has no non-degenerate edges");
      return nullptr;
    }
    fillet.Build();
    if (!fillet.IsDone() || fillet.Shape().IsNull()) {
      set_error("BRepFilletAPI_MakeFillet failed");
      return nullptr;
    }
    const TopoDS_Shape res = fillet.Shape();
    BRepCheck_Analyzer analyzer(res);
    if (!analyzer.IsValid()) {
      set_error("BRepFilletAPI_MakeFillet produced invalid shape per BRepCheck_Analyzer");
      return nullptr;
    }
    return new BswOcctShape{res};
  });
}

BSW_EXPORT BswOcctShape* bsw_occt_fillet_edge_by_midpoint(const BswOcctShape* s,
                                                          double mx,
                                                          double my,
                                                          double mz,
                                                          double tol,
                                                          double radius) {
  return ffi_guard<BswOcctShape*>(nullptr, [&]() -> BswOcctShape* {
    if (!s || s->shape.IsNull()) {
      set_error("bsw_occt_fillet_edge_by_midpoint: null shape");
      return nullptr;
    }
    if (!is_finite_pos(radius)) {
      set_error("bsw_occt_fillet_edge_by_midpoint: radius must be positive and finite");
      return nullptr;
    }
    TopoDS_Edge edge;
    if (!find_edge_by_midpoint(s->shape, mx, my, mz, tol, edge)) {
      return nullptr;
    }
    BRepFilletAPI_MakeFillet fillet(s->shape);
    fillet.Add(radius, edge);
    fillet.Build();
    if (!fillet.IsDone() || fillet.Shape().IsNull()) {
      set_error("BRepFilletAPI_MakeFillet failed for selected edge");
      return nullptr;
    }
    const TopoDS_Shape res = fillet.Shape();
    BRepCheck_Analyzer analyzer(res);
    if (!analyzer.IsValid()) {
      set_error("BRepFilletAPI_MakeFillet produced invalid shape per BRepCheck_Analyzer");
      return nullptr;
    }
    return new BswOcctShape{res};
  });
}

BSW_EXPORT BswOcctShape* bsw_occt_chamfer_edge_by_midpoint(const BswOcctShape* s,
                                                           double mx,
                                                           double my,
                                                           double mz,
                                                           double tol,
                                                           double distance) {
  return ffi_guard<BswOcctShape*>(nullptr, [&]() -> BswOcctShape* {
    if (!s || s->shape.IsNull()) {
      set_error("bsw_occt_chamfer_edge_by_midpoint: null shape");
      return nullptr;
    }
    if (!is_finite_pos(distance)) {
      set_error("bsw_occt_chamfer_edge_by_midpoint: distance must be positive and finite");
      return nullptr;
    }
    TopoDS_Edge edge;
    if (!find_edge_by_midpoint(s->shape, mx, my, mz, tol, edge)) {
      return nullptr;
    }
    BRepFilletAPI_MakeChamfer chamfer(s->shape);
    chamfer.Add(distance, edge);
    chamfer.Build();
    if (!chamfer.IsDone() || chamfer.Shape().IsNull()) {
      set_error("BRepFilletAPI_MakeChamfer failed for selected edge");
      return nullptr;
    }
    const TopoDS_Shape res = chamfer.Shape();
    BRepCheck_Analyzer analyzer(res);
    if (!analyzer.IsValid()) {
      set_error("BRepFilletAPI_MakeChamfer produced invalid shape per BRepCheck_Analyzer");
      return nullptr;
    }
    return new BswOcctShape{res};
  });
}

BSW_EXPORT BswOcctMesh* bsw_occt_tessellate(const BswOcctShape* s,
                                            double lin_deflection,
                                            double ang_deflection,
                                            int32_t run_parallel,
                                            double weld_tol) {
  return ffi_guard<BswOcctMesh*>(nullptr, [&]() -> BswOcctMesh* {
    if (!s || s->shape.IsNull()) {
      set_error("bsw_occt_tessellate: null shape");
      return nullptr;
    }
    if (!is_finite_pos(lin_deflection) || !is_finite_pos(ang_deflection)) {
      set_error("bsw_occt_tessellate: deflections must be positive and finite");
      return nullptr;
    }
    if (!std::isfinite(weld_tol) || weld_tol <= 0.0) {
      weld_tol = Precision::Confusion();
    }

    TopoDS_Shape work_shape = s->shape;
    BRepTools::Clean(work_shape);

    IMeshTools_Parameters params;
    params.Deflection = lin_deflection;
    params.Angle = ang_deflection;
    params.InParallel = (run_parallel != 0);
    params.Relative = false;

    BRepMesh_IncrementalMesh mesher(work_shape, params);
    if (!mesher.IsDone()) {
      set_error("BRepMesh_IncrementalMesh failed");
      return nullptr;
    }
    BRepLib::EnsureNormalConsistency(work_shape, 0.001, true);

    NCollection_IndexedMap<TopoDS_Shape, TopTools_ShapeMapHasher> face_map;
    TopExp::MapShapes(work_shape, TopAbs_FACE, face_map);
    if (face_map.Extent() == 0) {
      set_error("bsw_occt_tessellate: shape contains zero faces");
      return nullptr;
    }

    VertexWelder welder(weld_tol);
    std::vector<uint32_t> raw_indices;
    std::vector<uint32_t> face_ids;
    std::vector<double> raw_normal_accum;

    for (int f_idx = 1; f_idx <= face_map.Extent(); ++f_idx) {
      const TopoDS_Face& face = TopoDS::Face(face_map(f_idx));
      TopLoc_Location loc;
      const occ::handle<Poly_Triangulation>& tri = BRep_Tool::Triangulation(face, loc);
      if (tri.IsNull() || tri->NbTriangles() <= 0 || tri->NbNodes() <= 0) {
        set_error("face triangulation is missing or empty");
        return nullptr;
      }

      const gp_Trsf trsf = loc.Transformation();
      const bool has_trsf = !loc.IsIdentity();
      bool reverse_winding = (face.Orientation() == TopAbs_REVERSED);
      if (has_trsf && trsf.IsNegative()) {
        reverse_winding = !reverse_winding;
      }

      const int nb_nodes = tri->NbNodes();
      std::vector<uint32_t> node_to_welded(static_cast<size_t>(nb_nodes), 0);
      std::vector<gp_Pnt> world_pts(static_cast<size_t>(nb_nodes));
      std::vector<gp_Vec> world_norms(static_cast<size_t>(nb_nodes));
      const bool has_normals = tri->HasNormals();

      for (int n = 1; n <= nb_nodes; ++n) {
        gp_Pnt p = tri->Node(n);
        if (has_trsf) {
          p.Transform(trsf);
        }
        if (!is_finite_vec3(p.X(), p.Y(), p.Z())) {
          set_error("non-finite tessellation vertex");
          return nullptr;
        }
        world_pts[static_cast<size_t>(n - 1)] = p;
        node_to_welded[static_cast<size_t>(n - 1)] = welder.insert(p.X(), p.Y(), p.Z());

        if (has_normals) {
          const gp_Dir nd = tri->Normal(n);
          gp_Vec nv(nd.X(), nd.Y(), nd.Z());
          if (has_trsf) {
            nv.Transform(trsf);
          }
          if (face.Orientation() == TopAbs_REVERSED) {
            nv.Reverse();
          }
          world_norms[static_cast<size_t>(n - 1)] = nv;
        }
      }

      if (raw_normal_accum.size() < welder.positions().size()) {
        raw_normal_accum.resize(welder.positions().size(), 0.0);
      }

      const int nb_tris = tri->NbTriangles();
      for (int t = 1; t <= nb_tris; ++t) {
        int n1 = 0, n2 = 0, n3 = 0;
        tri->Triangle(t).Get(n1, n2, n3);
        if (n1 < 1 || n1 > nb_nodes || n2 < 1 || n2 > nb_nodes || n3 < 1 || n3 > nb_nodes) {
          set_error("triangle node index out of range");
          return nullptr;
        }
        if (reverse_winding) {
          std::swap(n2, n3);
        }
        const uint32_t i1 = node_to_welded[static_cast<size_t>(n1 - 1)];
        const uint32_t i2 = node_to_welded[static_cast<size_t>(n2 - 1)];
        const uint32_t i3 = node_to_welded[static_cast<size_t>(n3 - 1)];
        if (i1 == i2 || i2 == i3 || i3 == i1) {
          continue;
        }

        const gp_Pnt& p1 = world_pts[static_cast<size_t>(n1 - 1)];
        const gp_Pnt& p2 = world_pts[static_cast<size_t>(n2 - 1)];
        const gp_Pnt& p3 = world_pts[static_cast<size_t>(n3 - 1)];
        const gp_Vec tri_n = gp_Vec(p1, p2).Crossed(gp_Vec(p1, p3));

        raw_indices.push_back(i1);
        raw_indices.push_back(i2);
        raw_indices.push_back(i3);
        face_ids.push_back(static_cast<uint32_t>(f_idx - 1));

        const int nodes[3] = {n1, n2, n3};
        const uint32_t wids[3] = {i1, i2, i3};
        for (int k = 0; k < 3; ++k) {
          gp_Vec nv = has_normals ? world_norms[static_cast<size_t>(nodes[k] - 1)] : tri_n;
          if (!has_normals || !is_finite_vec3(nv.X(), nv.Y(), nv.Z()) || nv.Magnitude() < 1e-15) {
            nv = tri_n;
          } else if (nv.Dot(tri_n) < 0.0) {
            nv.Reverse();
          }
          const double mag = nv.Magnitude();
          if (mag > 1e-15 && std::isfinite(mag)) {
            nv /= mag;
            const size_t base = static_cast<size_t>(wids[k]) * 3;
            raw_normal_accum[base] += nv.X();
            raw_normal_accum[base + 1] += nv.Y();
            raw_normal_accum[base + 2] += nv.Z();
          }
        }
      }
    }

    if (raw_indices.empty()) {
      set_error("bsw_occt_tessellate: produced zero triangles");
      return nullptr;
    }

    // Compact vertices so zero unreferenced vertices remain (required for watertight fan check).
    const size_t raw_vcount = welder.positions().size() / 3;
    std::vector<int32_t> remap(raw_vcount, -1);
    std::vector<double> compact_verts;
    std::vector<double> compact_norms;
    compact_verts.reserve(raw_vcount * 3);
    compact_norms.reserve(raw_vcount * 3);

    for (uint32_t& idx : raw_indices) {
      int32_t mapped = remap[idx];
      if (mapped < 0) {
        mapped = static_cast<int32_t>(compact_verts.size() / 3);
        remap[idx] = mapped;
        const size_t base = static_cast<size_t>(idx) * 3;
        compact_verts.push_back(welder.positions()[base]);
        compact_verts.push_back(welder.positions()[base + 1]);
        compact_verts.push_back(welder.positions()[base + 2]);

        double nx = raw_normal_accum[base];
        double ny = raw_normal_accum[base + 1];
        double nz = raw_normal_accum[base + 2];
        const double mag = std::sqrt(nx * nx + ny * ny + nz * nz);
        if (mag > 1e-15 && std::isfinite(mag)) {
          nx /= mag;
          ny /= mag;
          nz /= mag;
        } else {
          nx = 0.0;
          ny = 0.0;
          nz = 1.0;
        }
        compact_norms.push_back(nx);
        compact_norms.push_back(ny);
        compact_norms.push_back(nz);
      }
      idx = static_cast<uint32_t>(mapped);
    }

    BswOcctMesh* mesh = new BswOcctMesh();
    mesh->vertices = std::move(compact_verts);
    mesh->normals = std::move(compact_norms);
    mesh->indices = std::move(raw_indices);
    mesh->face_ids = std::move(face_ids);
    mesh->face_count = static_cast<uint32_t>(face_map.Extent());
    return mesh;
  });
}

BSW_EXPORT int32_t bsw_occt_mesh_counts(const BswOcctMesh* m,
                                        uint32_t* out_verts,
                                        uint32_t* out_tris,
                                        uint32_t* out_faces) {
  return ffi_guard<int32_t>(-1, [&]() -> int32_t {
    if (!m) {
      set_error("bsw_occt_mesh_counts: null mesh");
      return -1;
    }
    if (out_verts) {
      *out_verts = static_cast<uint32_t>(m->vertices.size() / 3);
    }
    if (out_tris) {
      *out_tris = static_cast<uint32_t>(m->indices.size() / 3);
    }
    if (out_faces) {
      *out_faces = m->face_count;
    }
    return 0;
  });
}

BSW_EXPORT int32_t bsw_occt_mesh_copy_data(const BswOcctMesh* m,
                                           double* out_vertices_3n,
                                           double* out_normals_3n,
                                           uint32_t* out_indices_3t,
                                           uint32_t* out_face_ids_t) {
  return ffi_guard<int32_t>(-1, [&]() -> int32_t {
    if (!m) {
      set_error("bsw_occt_mesh_copy_data: null mesh");
      return -1;
    }
    if (out_vertices_3n && !m->vertices.empty()) {
      std::memcpy(out_vertices_3n, m->vertices.data(), m->vertices.size() * sizeof(double));
    }
    if (out_normals_3n && !m->normals.empty()) {
      std::memcpy(out_normals_3n, m->normals.data(), m->normals.size() * sizeof(double));
    }
    if (out_indices_3t && !m->indices.empty()) {
      std::memcpy(out_indices_3t, m->indices.data(), m->indices.size() * sizeof(uint32_t));
    }
    if (out_face_ids_t && !m->face_ids.empty()) {
      std::memcpy(out_face_ids_t, m->face_ids.data(), m->face_ids.size() * sizeof(uint32_t));
    }
    return 0;
  });
}

BSW_EXPORT void bsw_occt_mesh_free(BswOcctMesh* m) {
  try {
    delete m;
  } catch (...) {
  }
}

namespace {

BswOcctShape* finish_step_reader(STEPControl_Reader& reader,
                                 IFSelect_ReturnStatus status,
                                 int32_t require_closed_solid,
                                 char* out_unit_buf,
                                 size_t out_unit_cap,
                                 int32_t* out_roots) {
  if (status != IFSelect_RetDone) {
    set_error("STEPControl_Reader failed to parse STEP stream/file");
    return nullptr;
  }

  NCollection_Sequence<TCollection_AsciiString> len_units;
  NCollection_Sequence<TCollection_AsciiString> ang_units;
  NCollection_Sequence<TCollection_AsciiString> solid_ang_units;
  reader.FileUnits(len_units, ang_units, solid_ang_units);
  if (out_unit_buf && out_unit_cap > 0) {
    out_unit_buf[0] = '\0';
    if (!len_units.IsEmpty()) {
      const char* u = len_units.Value(1).ToCString();
      if (u) {
        const size_t n = std::min(std::strlen(u), out_unit_cap - 1);
        std::memcpy(out_unit_buf, u, n);
        out_unit_buf[n] = '\0';
      }
    }
  }

  const int nb_roots = reader.NbRootsForTransfer();
  if (out_roots) {
    *out_roots = nb_roots;
  }
  if (nb_roots <= 0) {
    set_error("STEP input contains zero transferable roots");
    return nullptr;
  }

  const int nb_transferred = reader.TransferRoots();
  if (nb_transferred <= 0 || reader.NbShapes() <= 0) {
    set_error("STEPControl_Reader::TransferRoots produced zero shapes");
    return nullptr;
  }

  const TopoDS_Shape shape = reader.OneShape();
  if (shape.IsNull()) {
    set_error("STEPControl_Reader::OneShape returned null shape");
    return nullptr;
  }

  if (require_closed_solid != 0) {
    std::string reason;
    if (!check_closed_solid_shape(shape, reason)) {
      set_error("STEP closed solid validation failed: " + reason);
      return nullptr;
    }
  } else {
    BRepCheck_Analyzer analyzer(shape);
    if (!analyzer.IsValid()) {
      set_error("STEP shape failed BRepCheck_Analyzer::IsValid()");
      return nullptr;
    }
  }

  return new BswOcctShape{shape};
}

bool configure_step_writer_params(const char* schema_name,
                                  const char* unit_name,
                                  DESTEP_Parameters& params) {
  params.InitFromStatic();
  params.WriteModelType = STEPControl_AsIs;

  const std::string schema = upper_ascii(schema_name);
  if (schema.empty() || schema == "AP214IS" || schema == "AP214") {
    Interface_Static::SetCVal("write.step.schema", "AP214IS");
    params.WriteSchema = DESTEP_Parameters::WriteMode_StepSchema_AP214IS;
  } else if (schema == "AP203") {
    Interface_Static::SetCVal("write.step.schema", "AP203");
    params.WriteSchema = DESTEP_Parameters::WriteMode_StepSchema_AP203;
  } else if (schema == "AP242DIS" || schema == "AP242") {
    Interface_Static::SetCVal("write.step.schema", "AP242DIS");
    params.WriteSchema = DESTEP_Parameters::WriteMode_StepSchema_AP242DIS;
  } else {
    set_error("unsupported STEP write schema: " + schema);
    return false;
  }

  const std::string unit = upper_ascii(unit_name);
  if (unit.empty() || unit == "MM") {
    Interface_Static::SetCVal("write.step.unit", "MM");
    params.WriteUnit = UnitsMethods_LengthUnit_Millimeter;
  } else if (unit == "M") {
    Interface_Static::SetCVal("write.step.unit", "M");
    params.WriteUnit = UnitsMethods_LengthUnit_Meter;
  } else if (unit == "INCH" || unit == "IN") {
    Interface_Static::SetCVal("write.step.unit", "INCH");
    params.WriteUnit = UnitsMethods_LengthUnit_Inch;
  } else {
    set_error("unsupported STEP write unit: " + unit);
    return false;
  }
  return true;
}

}  // namespace

BSW_EXPORT BswOcctShape* bsw_occt_read_step_bytes(const uint8_t* data,
                                                  size_t len,
                                                  int32_t require_closed_solid,
                                                  char* out_unit_buf,
                                                  size_t out_unit_cap,
                                                  int32_t* out_roots) {
  return ffi_guard<BswOcctShape*>(nullptr, [&]() -> BswOcctShape* {
    if (!data || len == 0) {
      set_error("bsw_occt_read_step_bytes: empty STEP buffer");
      return nullptr;
    }
    std::lock_guard<std::mutex> lock(g_step_mutex);
    Interface_Static::SetCVal("xstep.cascade.unit", "MM");
    STEPControl_Reader reader;
    std::string buf(reinterpret_cast<const char*>(data), len);
    std::istringstream iss(buf, std::ios::in | std::ios::binary);
    const IFSelect_ReturnStatus status = reader.ReadStream("memory.step", iss);
    return finish_step_reader(
        reader, status, require_closed_solid, out_unit_buf, out_unit_cap, out_roots);
  });
}

BSW_EXPORT BswOcctShape* bsw_occt_read_step_file(const char* path,
                                                 int32_t require_closed_solid,
                                                 char* out_unit_buf,
                                                 size_t out_unit_cap,
                                                 int32_t* out_roots) {
  return ffi_guard<BswOcctShape*>(nullptr, [&]() -> BswOcctShape* {
    if (!path || path[0] == '\0') {
      set_error("bsw_occt_read_step_file: empty path");
      return nullptr;
    }
    std::lock_guard<std::mutex> lock(g_step_mutex);
    Interface_Static::SetCVal("xstep.cascade.unit", "MM");
    STEPControl_Reader reader;
    const IFSelect_ReturnStatus status = reader.ReadFile(path);
    return finish_step_reader(
        reader, status, require_closed_solid, out_unit_buf, out_unit_cap, out_roots);
  });
}

BSW_EXPORT BswOcctByteBuf* bsw_occt_write_step_bytes(const BswOcctShape* s,
                                                     const char* schema_name,
                                                     const char* unit_name) {
  return ffi_guard<BswOcctByteBuf*>(nullptr, [&]() -> BswOcctByteBuf* {
    if (!s || s->shape.IsNull()) {
      set_error("bsw_occt_write_step_bytes: null shape");
      return nullptr;
    }
    std::lock_guard<std::mutex> lock(g_step_mutex);
    DESTEP_Parameters params;
    if (!configure_step_writer_params(schema_name, unit_name, params)) {
      return nullptr;
    }
    STEPControl_Writer writer;
    const IFSelect_ReturnStatus t_status =
        writer.Transfer(s->shape, STEPControl_AsIs, params);
    if (t_status != IFSelect_RetDone) {
      set_error("STEPControl_Writer::Transfer failed");
      return nullptr;
    }
    std::ostringstream oss(std::ios::out | std::ios::binary);
    const IFSelect_ReturnStatus w_status = writer.WriteStream(oss);
    if (w_status != IFSelect_RetDone) {
      set_error("STEPControl_Writer::WriteStream failed");
      return nullptr;
    }
    return new BswOcctByteBuf{oss.str()};
  });
}

BSW_EXPORT int32_t bsw_occt_write_step_file(const BswOcctShape* s,
                                            const char* path,
                                            const char* schema_name,
                                            const char* unit_name) {
  return ffi_guard<int32_t>(-1, [&]() -> int32_t {
    if (!s || s->shape.IsNull() || !path || path[0] == '\0') {
      set_error("bsw_occt_write_step_file: null shape or empty path");
      return -1;
    }
    std::lock_guard<std::mutex> lock(g_step_mutex);
    DESTEP_Parameters params;
    if (!configure_step_writer_params(schema_name, unit_name, params)) {
      return -1;
    }
    STEPControl_Writer writer;
    const IFSelect_ReturnStatus t_status =
        writer.Transfer(s->shape, STEPControl_AsIs, params);
    if (t_status != IFSelect_RetDone) {
      set_error("STEPControl_Writer::Transfer failed");
      return -1;
    }
    const IFSelect_ReturnStatus w_status = writer.Write(path);
    if (w_status != IFSelect_RetDone) {
      set_error("STEPControl_Writer::Write failed");
      return -1;
    }
    return 0;
  });
}

BSW_EXPORT const uint8_t* bsw_occt_bytes_data(const BswOcctByteBuf* b, size_t* out_len) {
  if (!b) {
    if (out_len) {
      *out_len = 0;
    }
    return nullptr;
  }
  if (out_len) {
    *out_len = b->data.size();
  }
  return reinterpret_cast<const uint8_t*>(b->data.data());
}

BSW_EXPORT void bsw_occt_bytes_free(BswOcctByteBuf* b) {
  try {
    delete b;
  } catch (...) {
  }
}

namespace {

constexpr double kPi = 3.141592653589793238462643383279502884;

bool ensure_positive_solid_orientation(TopoDS_Shape& shape) {
  GProp_GProps vprops;
  BRepGProp::VolumeProperties(shape, vprops, 1e-7, false, true);
  if (!std::isfinite(vprops.Mass())) {
    set_error("computed non-finite solid volume");
    return false;
  }
  if (vprops.Mass() < 0.0) {
    if (shape.ShapeType() == TopAbs_SOLID) {
      TopoDS_Solid solid = TopoDS::Solid(shape);
      BRepLib::OrientClosedSolid(solid);
      shape = solid;
    } else {
      shape.Reverse();
    }
    GProp_GProps vprops2;
    BRepGProp::VolumeProperties(shape, vprops2, 1e-7, false, true);
    if (!std::isfinite(vprops2.Mass()) || vprops2.Mass() <= 0.0) {
      set_error("solid orientation check failed: non-positive volume");
      return false;
    }
  } else if (vprops.Mass() <= 1e-12) {
    set_error("generated solid has zero volume");
    return false;
  }
  return true;
}

double wire_signed_area_2d(const TopoDS_Wire& wire,
                           const gp_Pnt& orig,
                           const gp_Dir& x_u,
                           const gp_Dir& y_u) {
  double area2 = 0.0;
  for (BRepTools_WireExplorer wexp(wire); wexp.More(); wexp.Next()) {
    const TopoDS_Edge& edge = wexp.Current();
    if (BRep_Tool::Degenerated(edge)) {
      continue;
    }
    BRepAdaptor_Curve curve(edge);
    const double u0 = curve.FirstParameter();
    const double u1 = curve.LastParameter();
    const bool reversed = (edge.Orientation() == TopAbs_REVERSED);
    const int steps = (curve.GetType() == GeomAbs_Line) ? 1 : 32;
    double prev_u = 0.0;
    double prev_v = 0.0;
    for (int s = 0; s <= steps; ++s) {
      const double t = static_cast<double>(s) / static_cast<double>(steps);
      const double param = reversed ? (u1 + (u0 - u1) * t) : (u0 + (u1 - u0) * t);
      const gp_Pnt p = curve.Value(param);
      const gp_Vec rel(orig, p);
      const double pu = rel.Dot(gp_Vec(x_u));
      const double pv = rel.Dot(gp_Vec(y_u));
      if (s > 0) {
        area2 += prev_u * pv - pu * prev_v;
      }
      prev_u = pu;
      prev_v = pv;
    }
  }
  return 0.5 * area2;
}

bool build_planar_face_from_profile(const double* plane_9,
                                    const BswOcctSeg2D* segs,
                                    const uint32_t* loop_seg_counts,
                                    uint32_t loop_count,
                                    TopoDS_Face& out_face,
                                    gp_Dir& out_normal) {
  if (!plane_9 || !segs || !loop_seg_counts || loop_count == 0) {
    set_error("profile: null input pointer or zero loops");
    return false;
  }
  for (int i = 0; i < 9; ++i) {
    if (!std::isfinite(plane_9[i])) {
      set_error("profile: non-finite plane parameter");
      return false;
    }
  }
  const gp_Vec n_vec(plane_9[3], plane_9[4], plane_9[5]);
  const gp_Vec x_vec(plane_9[6], plane_9[7], plane_9[8]);
  if (n_vec.Magnitude() <= Precision::Confusion() || x_vec.Magnitude() <= Precision::Confusion()) {
    set_error("profile: plane normal or x_axis has zero length");
    return false;
  }
  const gp_Dir n_dir(n_vec);
  const gp_Dir x_dir_raw(x_vec);
  if (std::fabs(n_dir.Dot(x_dir_raw)) > 1.0 - 1e-6) {
    set_error("profile: plane x_axis is collinear with normal");
    return false;
  }

  const gp_Ax3 ax3(gp_Pnt(plane_9[0], plane_9[1], plane_9[2]), n_dir, x_dir_raw);
  const gp_Pnt orig = ax3.Location();
  const gp_Dir x_u = ax3.XDirection();
  const gp_Dir y_u = ax3.YDirection();
  const gp_Dir n_u = ax3.Direction();
  out_normal = n_u;
  const gp_Pln pln(ax3);

  auto to_3d = [&](double u, double v) -> gp_Pnt {
    return gp_Pnt(orig.X() + u * x_u.X() + v * y_u.X(),
                  orig.Y() + u * x_u.Y() + v * y_u.Y(),
                  orig.Z() + u * x_u.Z() + v * y_u.Z());
  };

  std::vector<TopoDS_Wire> wires;
  wires.reserve(loop_count);
  size_t seg_offset = 0;

  for (uint32_t l = 0; l < loop_count; ++l) {
    const uint32_t count = loop_seg_counts[l];
    if (count == 0) {
      set_error("profile: empty loop");
      return false;
    }

    TopoDS_Wire wire;
    if (count == 1 && segs[seg_offset].kind == 2) {
      const BswOcctSeg2D& s = segs[seg_offset];
      if (!std::isfinite(s.x0) || !std::isfinite(s.y0) || !is_finite_pos(s.x1)) {
        set_error("profile: invalid circle parameters");
        return false;
      }
      const gp_Ax2 circ_ax(to_3d(s.x0, s.y0), n_u, x_u);
      const gp_Circ circ(circ_ax, s.x1);
      BRepBuilderAPI_MakeEdge edge_mk(circ);
      if (!edge_mk.IsDone()) {
        set_error("profile: failed to create circular edge");
        return false;
      }
      BRepBuilderAPI_MakeWire wire_mk(edge_mk.Edge());
      if (!wire_mk.IsDone()) {
        set_error("profile: failed to create circular wire");
        return false;
      }
      wire = wire_mk.Wire();
      if (l > 0) {
        wire.Reverse();
      }
    } else {
      BRepBuilderAPI_MakeWire wire_mk;
      for (uint32_t k = 0; k < count; ++k) {
        const BswOcctSeg2D& s = segs[seg_offset + k];
        if (s.kind == 0) {
          if (!std::isfinite(s.x0) || !std::isfinite(s.y0) || !std::isfinite(s.x1) ||
              !std::isfinite(s.y1)) {
            set_error("profile: non-finite line endpoint");
            return false;
          }
          const gp_Pnt p0 = to_3d(s.x0, s.y0);
          const gp_Pnt p1 = to_3d(s.x1, s.y1);
          if (p0.Distance(p1) <= Precision::Confusion()) {
            set_error("profile: degenerate zero-length line segment");
            return false;
          }
          BRepBuilderAPI_MakeEdge edge_mk(p0, p1);
          if (!edge_mk.IsDone()) {
            set_error("profile: failed to build line edge");
            return false;
          }
          wire_mk.Add(edge_mk.Edge());
        } else if (s.kind == 1) {
          if (!std::isfinite(s.x0) || !std::isfinite(s.y0) || !std::isfinite(s.x1) ||
              !std::isfinite(s.y1) || !std::isfinite(s.x2) || !std::isfinite(s.y2)) {
            set_error("profile: non-finite arc point");
            return false;
          }
          const gp_Pnt p0 = to_3d(s.x0, s.y0);
          const gp_Pnt p1 = to_3d(s.x1, s.y1);
          const gp_Pnt p2 = to_3d(s.x2, s.y2);
          GC_MakeArcOfCircle arc_mk(p0, p1, p2);
          if (!arc_mk.IsDone()) {
            set_error("profile: failed to build 3-point circular arc (points may be collinear or coincident)");
            return false;
          }
          BRepBuilderAPI_MakeEdge edge_mk(arc_mk.Value());
          if (!edge_mk.IsDone()) {
            set_error("profile: failed to build arc edge");
            return false;
          }
          wire_mk.Add(edge_mk.Edge());
        } else {
          set_error("profile: invalid segment kind or Circle mixed with other segments in loop");
          return false;
        }
        if (!wire_mk.IsDone()) {
          set_error("profile: segments do not form a connected wire");
          return false;
        }
      }
      wire = wire_mk.Wire();
      if (!BRep_Tool::IsClosed(wire)) {
        set_error("profile: wire loop is not closed");
        return false;
      }
      const double area = wire_signed_area_2d(wire, orig, x_u, y_u);
      if (!std::isfinite(area) || std::fabs(area) <= 1e-10) {
        set_error("profile: degenerate zero-area loop");
        return false;
      }
      if (l == 0 && area < 0.0) {
        wire.Reverse();
      } else if (l > 0 && area > 0.0) {
        wire.Reverse();
      }
    }

    wires.push_back(wire);
    seg_offset += count;
  }

  BRepBuilderAPI_MakeFace face_mk(pln, wires[0], true);
  if (!face_mk.IsDone() || face_mk.Face().IsNull()) {
    set_error("profile: BRepBuilderAPI_MakeFace failed on outer wire");
    return false;
  }
  for (size_t i = 1; i < wires.size(); ++i) {
    face_mk.Add(wires[i]);
    if (!face_mk.IsDone()) {
      set_error("profile: failed to add inner hole wire to face");
      return false;
    }
  }
  TopoDS_Face face = face_mk.Face();
  ShapeFix_Face sff(face);
  sff.FixOrientation();
  sff.Perform();
  face = sff.Face();

  BRepCheck_Analyzer analyzer(face);
  if (!analyzer.IsValid()) {
    set_error("profile: resulting planar face failed BRepCheck_Analyzer");
    return false;
  }
  out_face = face;
  return true;
}

}  // namespace

BSW_EXPORT BswOcctShape* bsw_occt_make_prism(const double* plane_9,
                                             const BswOcctSeg2D* segs,
                                             const uint32_t* loop_seg_counts,
                                             uint32_t loop_count,
                                             double vx,
                                             double vy,
                                             double vz) {
  return ffi_guard<BswOcctShape*>(nullptr, [&]() -> BswOcctShape* {
    if (!is_finite_vec3(vx, vy, vz)) {
      set_error("bsw_occt_make_prism: non-finite extrusion vector");
      return nullptr;
    }
    const gp_Vec vec(vx, vy, vz);
    if (vec.Magnitude() <= Precision::Confusion()) {
      set_error("bsw_occt_make_prism: extrusion vector has zero length");
      return nullptr;
    }
    TopoDS_Face face;
    gp_Dir plane_normal;
    if (!build_planar_face_from_profile(
            plane_9, segs, loop_seg_counts, loop_count, face, plane_normal)) {
      return nullptr;
    }
    if (std::fabs(vec.Normalized().Dot(gp_Vec(plane_normal))) <= 1e-6) {
      set_error("bsw_occt_make_prism: extrusion vector lies in the profile plane");
      return nullptr;
    }
    BRepPrimAPI_MakePrism maker(face, vec, true, true);
    maker.Build();
    if (!maker.IsDone() || maker.Shape().IsNull()) {
      set_error("BRepPrimAPI_MakePrism failed");
      return nullptr;
    }
    TopoDS_Shape res = maker.Shape();
    if (!ensure_positive_solid_orientation(res)) {
      return nullptr;
    }
    std::string reason;
    if (!check_closed_solid_shape(res, reason)) {
      set_error("BRepPrimAPI_MakePrism produced invalid solid: " + reason);
      return nullptr;
    }
    return new BswOcctShape{res};
  });
}

BSW_EXPORT BswOcctShape* bsw_occt_make_revol(const double* plane_9,
                                             const BswOcctSeg2D* segs,
                                             const uint32_t* loop_seg_counts,
                                             uint32_t loop_count,
                                             double ax_ox,
                                             double ax_oy,
                                             double ax_oz,
                                             double ax_dx,
                                             double ax_dy,
                                             double ax_dz,
                                             double angle_rad) {
  return ffi_guard<BswOcctShape*>(nullptr, [&]() -> BswOcctShape* {
    if (!is_finite_vec3(ax_ox, ax_oy, ax_oz) || !is_finite_vec3(ax_dx, ax_dy, ax_dz) ||
        !std::isfinite(angle_rad)) {
      set_error("bsw_occt_make_revol: non-finite axis or angle");
      return nullptr;
    }
    const gp_Vec dir_vec(ax_dx, ax_dy, ax_dz);
    if (dir_vec.Magnitude() <= Precision::Confusion()) {
      set_error("bsw_occt_make_revol: axis direction has zero length");
      return nullptr;
    }
    const double abs_angle = std::fabs(angle_rad);
    if (abs_angle <= 1e-7 || abs_angle > 2.0 * kPi + 1e-6) {
      set_error("bsw_occt_make_revol: |angle_rad| must be in (0, 2*PI]");
      return nullptr;
    }
    TopoDS_Face face;
    gp_Dir plane_normal;
    if (!build_planar_face_from_profile(
            plane_9, segs, loop_seg_counts, loop_count, face, plane_normal)) {
      return nullptr;
    }
    const gp_Ax1 axis(gp_Pnt(ax_ox, ax_oy, ax_oz), gp_Dir(dir_vec));
    TopoDS_Shape res;
    if (abs_angle >= 2.0 * kPi - 1e-7) {
      BRepPrimAPI_MakeRevol maker(face, axis, true);
      maker.Build();
      if (!maker.IsDone() || maker.Shape().IsNull()) {
        set_error("BRepPrimAPI_MakeRevol (full) failed");
        return nullptr;
      }
      res = maker.Shape();
    } else {
      BRepPrimAPI_MakeRevol maker(face, axis, angle_rad, true);
      maker.Build();
      if (!maker.IsDone() || maker.Shape().IsNull()) {
        set_error("BRepPrimAPI_MakeRevol (partial) failed");
        return nullptr;
      }
      res = maker.Shape();
    }
    if (!ensure_positive_solid_orientation(res)) {
      return nullptr;
    }
    std::string reason;
    if (!check_closed_solid_shape(res, reason)) {
      set_error("BRepPrimAPI_MakeRevol produced invalid solid: " + reason);
      return nullptr;
    }
    return new BswOcctShape{res};
  });
}

BSW_EXPORT BswOcctShape* bsw_occt_transform_translate(const BswOcctShape* s,
                                                      double dx,
                                                      double dy,
                                                      double dz) {
  return ffi_guard<BswOcctShape*>(nullptr, [&]() -> BswOcctShape* {
    if (!s || s->shape.IsNull()) {
      set_error("bsw_occt_transform_translate: null shape");
      return nullptr;
    }
    if (!is_finite_vec3(dx, dy, dz)) {
      set_error("bsw_occt_transform_translate: non-finite translation vector");
      return nullptr;
    }
    gp_Trsf trsf;
    trsf.SetTranslation(gp_Vec(dx, dy, dz));
    BRepBuilderAPI_Transform xform(s->shape, trsf, true);
    if (!xform.IsDone() || xform.Shape().IsNull()) {
      set_error("BRepBuilderAPI_Transform (translate) failed");
      return nullptr;
    }
    return new BswOcctShape{xform.Shape()};
  });
}

BSW_EXPORT BswOcctShape* bsw_occt_transform_rotate(const BswOcctShape* s,
                                                   double ox,
                                                   double oy,
                                                   double oz,
                                                   double ax,
                                                   double ay,
                                                   double az,
                                                   double angle_rad) {
  return ffi_guard<BswOcctShape*>(nullptr, [&]() -> BswOcctShape* {
    if (!s || s->shape.IsNull()) {
      set_error("bsw_occt_transform_rotate: null shape");
      return nullptr;
    }
    if (!is_finite_vec3(ox, oy, oz) || !is_finite_vec3(ax, ay, az) || !std::isfinite(angle_rad)) {
      set_error("bsw_occt_transform_rotate: non-finite axis or angle");
      return nullptr;
    }
    const gp_Vec axis_vec(ax, ay, az);
    if (axis_vec.Magnitude() <= Precision::Confusion()) {
      set_error("bsw_occt_transform_rotate: axis vector has zero length");
      return nullptr;
    }
    gp_Trsf trsf;
    trsf.SetRotation(gp_Ax1(gp_Pnt(ox, oy, oz), gp_Dir(axis_vec)), angle_rad);
    BRepBuilderAPI_Transform xform(s->shape, trsf, true);
    if (!xform.IsDone() || xform.Shape().IsNull()) {
      set_error("BRepBuilderAPI_Transform (rotate) failed");
      return nullptr;
    }
    return new BswOcctShape{xform.Shape()};
  });
}

BSW_EXPORT BswOcctShape* bsw_occt_fillet_edges_by_midpoints(const BswOcctShape* s,
                                                            const double* midpoints_3n,
                                                            size_t count,
                                                            double tol,
                                                            double radius) {
  return ffi_guard<BswOcctShape*>(nullptr, [&]() -> BswOcctShape* {
    if (!s || s->shape.IsNull()) {
      set_error("bsw_occt_fillet_edges_by_midpoints: null shape");
      return nullptr;
    }
    if (!midpoints_3n || count == 0) {
      set_error("bsw_occt_fillet_edges_by_midpoints: empty midpoints");
      return nullptr;
    }
    if (!is_finite_pos(radius) || !is_finite_pos(tol)) {
      set_error("bsw_occt_fillet_edges_by_midpoints: tol and radius must be positive and finite");
      return nullptr;
    }
    BRepFilletAPI_MakeFillet fillet(s->shape);
    for (size_t i = 0; i < count; ++i) {
      TopoDS_Edge edge;
      if (!find_edge_by_midpoint(s->shape,
                                 midpoints_3n[i * 3],
                                 midpoints_3n[i * 3 + 1],
                                 midpoints_3n[i * 3 + 2],
                                 tol,
                                 edge)) {
        return nullptr;
      }
      fillet.Add(radius, edge);
    }
    fillet.Build();
    if (!fillet.IsDone() || fillet.Shape().IsNull()) {
      set_error("BRepFilletAPI_MakeFillet failed for selected edges");
      return nullptr;
    }
    const TopoDS_Shape res = fillet.Shape();
    BRepCheck_Analyzer analyzer(res);
    if (!analyzer.IsValid()) {
      set_error("BRepFilletAPI_MakeFillet produced invalid shape per BRepCheck_Analyzer");
      return nullptr;
    }
    return new BswOcctShape{res};
  });
}

BSW_EXPORT BswOcctShape* bsw_occt_chamfer_edges_by_midpoints(const BswOcctShape* s,
                                                             const double* midpoints_3n,
                                                             size_t count,
                                                             double tol,
                                                             double distance) {
  return ffi_guard<BswOcctShape*>(nullptr, [&]() -> BswOcctShape* {
    if (!s || s->shape.IsNull()) {
      set_error("bsw_occt_chamfer_edges_by_midpoints: null shape");
      return nullptr;
    }
    if (!midpoints_3n || count == 0) {
      set_error("bsw_occt_chamfer_edges_by_midpoints: empty midpoints");
      return nullptr;
    }
    if (!is_finite_pos(distance) || !is_finite_pos(tol)) {
      set_error("bsw_occt_chamfer_edges_by_midpoints: tol and distance must be positive and finite");
      return nullptr;
    }
    BRepFilletAPI_MakeChamfer chamfer(s->shape);
    for (size_t i = 0; i < count; ++i) {
      TopoDS_Edge edge;
      if (!find_edge_by_midpoint(s->shape,
                                 midpoints_3n[i * 3],
                                 midpoints_3n[i * 3 + 1],
                                 midpoints_3n[i * 3 + 2],
                                 tol,
                                 edge)) {
        return nullptr;
      }
      chamfer.Add(distance, edge);
    }
    chamfer.Build();
    if (!chamfer.IsDone() || chamfer.Shape().IsNull()) {
      set_error("BRepFilletAPI_MakeChamfer failed for selected edges");
      return nullptr;
    }
    const TopoDS_Shape res = chamfer.Shape();
    BRepCheck_Analyzer analyzer(res);
    if (!analyzer.IsValid()) {
      set_error("BRepFilletAPI_MakeChamfer produced invalid shape per BRepCheck_Analyzer");
      return nullptr;
    }
    return new BswOcctShape{res};
  });
}

BSW_EXPORT BswOcctShape* bsw_occt_fillet_edges_by_indices(const BswOcctShape* s,
                                                          const uint32_t* edge_indices,
                                                          size_t count,
                                                          double radius) {
  return ffi_guard<BswOcctShape*>(nullptr, [&]() -> BswOcctShape* {
    if (!s || s->shape.IsNull()) {
      set_error("bsw_occt_fillet_edges_by_indices: null shape");
      return nullptr;
    }
    if (!edge_indices || count == 0) {
      set_error("bsw_occt_fillet_edges_by_indices: empty edge_indices");
      return nullptr;
    }
    if (!is_finite_pos(radius)) {
      set_error("bsw_occt_fillet_edges_by_indices: radius must be positive and finite");
      return nullptr;
    }
    NCollection_IndexedMap<TopoDS_Shape, TopTools_ShapeMapHasher> edge_map;
    TopExp::MapShapes(s->shape, TopAbs_EDGE, edge_map);
    const uint32_t extent = static_cast<uint32_t>(edge_map.Extent());
    std::vector<uint32_t> unique_ids(edge_indices, edge_indices + count);
    std::sort(unique_ids.begin(), unique_ids.end());
    unique_ids.erase(std::unique(unique_ids.begin(), unique_ids.end()), unique_ids.end());

    BRepFilletAPI_MakeFillet fillet(s->shape);
    for (uint32_t idx : unique_ids) {
      if (idx >= extent) {
        set_error("bsw_occt_fillet_edges_by_indices: edge index out of range");
        return nullptr;
      }
      const TopoDS_Edge& edge = TopoDS::Edge(edge_map(static_cast<int>(idx) + 1));
      if (BRep_Tool::Degenerated(edge)) {
        set_error("bsw_occt_fillet_edges_by_indices: selected edge is degenerated");
        return nullptr;
      }
      fillet.Add(radius, edge);
    }
    fillet.Build();
    if (!fillet.IsDone() || fillet.Shape().IsNull()) {
      set_error("BRepFilletAPI_MakeFillet failed for selected edge indices");
      return nullptr;
    }
    const TopoDS_Shape res = fillet.Shape();
    BRepCheck_Analyzer analyzer(res);
    if (!analyzer.IsValid()) {
      set_error("BRepFilletAPI_MakeFillet produced invalid shape per BRepCheck_Analyzer");
      return nullptr;
    }
    return new BswOcctShape{res};
  });
}

BSW_EXPORT BswOcctShape* bsw_occt_chamfer_edges_by_indices(const BswOcctShape* s,
                                                           const uint32_t* edge_indices,
                                                           size_t count,
                                                           double distance) {
  return ffi_guard<BswOcctShape*>(nullptr, [&]() -> BswOcctShape* {
    if (!s || s->shape.IsNull()) {
      set_error("bsw_occt_chamfer_edges_by_indices: null shape");
      return nullptr;
    }
    if (!edge_indices || count == 0) {
      set_error("bsw_occt_chamfer_edges_by_indices: empty edge_indices");
      return nullptr;
    }
    if (!is_finite_pos(distance)) {
      set_error("bsw_occt_chamfer_edges_by_indices: distance must be positive and finite");
      return nullptr;
    }
    NCollection_IndexedMap<TopoDS_Shape, TopTools_ShapeMapHasher> edge_map;
    TopExp::MapShapes(s->shape, TopAbs_EDGE, edge_map);
    const uint32_t extent = static_cast<uint32_t>(edge_map.Extent());
    std::vector<uint32_t> unique_ids(edge_indices, edge_indices + count);
    std::sort(unique_ids.begin(), unique_ids.end());
    unique_ids.erase(std::unique(unique_ids.begin(), unique_ids.end()), unique_ids.end());

    BRepFilletAPI_MakeChamfer chamfer(s->shape);
    for (uint32_t idx : unique_ids) {
      if (idx >= extent) {
        set_error("bsw_occt_chamfer_edges_by_indices: edge index out of range");
        return nullptr;
      }
      const TopoDS_Edge& edge = TopoDS::Edge(edge_map(static_cast<int>(idx) + 1));
      if (BRep_Tool::Degenerated(edge)) {
        set_error("bsw_occt_chamfer_edges_by_indices: selected edge is degenerated");
        return nullptr;
      }
      chamfer.Add(distance, edge);
    }
    chamfer.Build();
    if (!chamfer.IsDone() || chamfer.Shape().IsNull()) {
      set_error("BRepFilletAPI_MakeChamfer failed for selected edge indices");
      return nullptr;
    }
    const TopoDS_Shape res = chamfer.Shape();
    BRepCheck_Analyzer analyzer(res);
    if (!analyzer.IsValid()) {
      set_error("BRepFilletAPI_MakeChamfer produced invalid shape per BRepCheck_Analyzer");
      return nullptr;
    }
    return new BswOcctShape{res};
  });
}

BSW_EXPORT BswOcctEdgeList* bsw_occt_inspect_edges(const BswOcctShape* s, double deflection) {
  return ffi_guard<BswOcctEdgeList*>(nullptr, [&]() -> BswOcctEdgeList* {
    if (!s || s->shape.IsNull()) {
      set_error("bsw_occt_inspect_edges: null shape");
      return nullptr;
    }
    if (!is_finite_pos(deflection)) {
      set_error("bsw_occt_inspect_edges: deflection must be positive and finite");
      return nullptr;
    }

    NCollection_IndexedMap<TopoDS_Shape, TopTools_ShapeMapHasher> face_map;
    TopExp::MapShapes(s->shape, TopAbs_FACE, face_map);

    NCollection_IndexedMap<TopoDS_Shape, TopTools_ShapeMapHasher> edge_map;
    TopExp::MapShapes(s->shape, TopAbs_EDGE, edge_map);

    NCollection_IndexedDataMap<TopoDS_Shape,
                               NCollection_List<TopoDS_Shape>,
                               TopTools_ShapeMapHasher>
        edge_face_map;
    TopExp::MapShapesAndAncestors(s->shape, TopAbs_EDGE, TopAbs_FACE, edge_face_map);

    auto* out = new BswOcctEdgeList();
    out->edges.reserve(static_cast<size_t>(edge_map.Extent()));

    for (int i = 1; i <= edge_map.Extent(); ++i) {
      const TopoDS_Edge& edge = TopoDS::Edge(edge_map(i));
      if (BRep_Tool::Degenerated(edge)) {
        continue;
      }
      BRepAdaptor_Curve curve(edge);
      const double u0 = curve.FirstParameter();
      const double u1 = curve.LastParameter();
      if (!std::isfinite(u0) || !std::isfinite(u1)) {
        continue;
      }

      BswOcctEdgeRecord rec{};
      rec.edge_id = static_cast<uint32_t>(i - 1);
      rec.is_seam = 0;
      rec.is_full_circle = 0;

      GProp_GProps lprops;
      BRepGProp::LinearProperties(edge, lprops);
      rec.length_mm = std::isfinite(lprops.Mass()) ? lprops.Mass() : 0.0;

      const gp_Pnt mid = curve.Value(0.5 * (u0 + u1));
      rec.midpoint[0] = mid.X();
      rec.midpoint[1] = mid.Y();
      rec.midpoint[2] = mid.Z();

      rec.adj_face_offset = static_cast<uint32_t>(out->adj_faces.size());
      if (edge_face_map.Contains(edge)) {
        const NCollection_List<TopoDS_Shape>& faces = edge_face_map.FindFromKey(edge);
        std::vector<uint32_t> fids;
        for (auto it = faces.cbegin(); it != faces.cend(); ++it) {
          const TopoDS_Face& f = TopoDS::Face(*it);
          const int f_idx = face_map.FindIndex(f);
          if (f_idx >= 1) {
            const uint32_t fid = static_cast<uint32_t>(f_idx - 1);
            if (BRep_Tool::IsClosed(edge, f) ||
                std::find(fids.begin(), fids.end(), fid) != fids.end()) {
              rec.is_seam = 1;
            }
            if (std::find(fids.begin(), fids.end(), fid) == fids.end()) {
              fids.push_back(fid);
            }
          }
        }
        std::sort(fids.begin(), fids.end());
        for (uint32_t fid : fids) {
          out->adj_faces.push_back(fid);
        }
        rec.adj_face_len = static_cast<uint32_t>(fids.size());
      }

      const GeomAbs_CurveType ctype = curve.GetType();
      if (ctype == GeomAbs_Line) {
        rec.curve_kind = 0;
        const gp_Pnt p0 = curve.Value(u0);
        const gp_Pnt p1 = curve.Value(u1);
        rec.geom[0] = p0.X();
        rec.geom[1] = p0.Y();
        rec.geom[2] = p0.Z();
        rec.geom[3] = p1.X();
        rec.geom[4] = p1.Y();
        rec.geom[5] = p1.Z();
      } else if (ctype == GeomAbs_Circle) {
        rec.curve_kind = 1;
        const gp_Circ circ = curve.Circle();
        const gp_Pnt c = circ.Location();
        const gp_Dir n = circ.Axis().Direction();
        const gp_Dir x = circ.XAxis().Direction();
        rec.geom[0] = c.X();
        rec.geom[1] = c.Y();
        rec.geom[2] = c.Z();
        rec.geom[3] = n.X();
        rec.geom[4] = n.Y();
        rec.geom[5] = n.Z();
        rec.geom[6] = x.X();
        rec.geom[7] = x.Y();
        rec.geom[8] = x.Z();
        rec.geom[9] = circ.Radius();
        rec.geom[10] = u0;
        rec.geom[11] = u1;
        rec.is_full_circle = (std::fabs(u1 - u0) >= 2.0 * kPi - 1e-5) ? 1 : 0;
      } else {
        rec.curve_kind = 2;
        rec.poly_offset = static_cast<uint32_t>(out->poly_points.size() / 3);
        GCPnts_QuasiUniformDeflection sampler(curve, deflection, u0, u1);
        if (sampler.IsDone() && sampler.NbPoints() >= 2) {
          const int nb = sampler.NbPoints();
          for (int k = 1; k <= nb; ++k) {
            const gp_Pnt pt = sampler.Value(k);
            out->poly_points.push_back(pt.X());
            out->poly_points.push_back(pt.Y());
            out->poly_points.push_back(pt.Z());
          }
          rec.poly_len = static_cast<uint32_t>(nb);
        } else {
          constexpr int kFallbackPts = 33;
          for (int k = 0; k < kFallbackPts; ++k) {
            const double t = static_cast<double>(k) / static_cast<double>(kFallbackPts - 1);
            const gp_Pnt pt = curve.Value(u0 + (u1 - u0) * t);
            out->poly_points.push_back(pt.X());
            out->poly_points.push_back(pt.Y());
            out->poly_points.push_back(pt.Z());
          }
          rec.poly_len = static_cast<uint32_t>(kFallbackPts);
        }
      }
      out->edges.push_back(rec);
    }

    return out;
  });
}

BSW_EXPORT int32_t bsw_occt_edge_list_counts(const BswOcctEdgeList* list,
                                             uint32_t* out_edges,
                                             uint32_t* out_poly_pts,
                                             uint32_t* out_adj_faces) {
  return ffi_guard<int32_t>(-1, [&]() -> int32_t {
    if (!list) {
      set_error("bsw_occt_edge_list_counts: null edge list");
      return -1;
    }
    if (out_edges) {
      *out_edges = static_cast<uint32_t>(list->edges.size());
    }
    if (out_poly_pts) {
      *out_poly_pts = static_cast<uint32_t>(list->poly_points.size() / 3);
    }
    if (out_adj_faces) {
      *out_adj_faces = static_cast<uint32_t>(list->adj_faces.size());
    }
    return 0;
  });
}

BSW_EXPORT int32_t bsw_occt_edge_list_copy(const BswOcctEdgeList* list,
                                           BswOcctEdgeRecord* out_edges,
                                           double* out_poly_pts_3p,
                                           uint32_t* out_adj_faces) {
  return ffi_guard<int32_t>(-1, [&]() -> int32_t {
    if (!list) {
      set_error("bsw_occt_edge_list_copy: null edge list");
      return -1;
    }
    if (out_edges && !list->edges.empty()) {
      std::memcpy(out_edges, list->edges.data(), list->edges.size() * sizeof(BswOcctEdgeRecord));
    }
    if (out_poly_pts_3p && !list->poly_points.empty()) {
      std::memcpy(
          out_poly_pts_3p, list->poly_points.data(), list->poly_points.size() * sizeof(double));
    }
    if (out_adj_faces && !list->adj_faces.empty()) {
      std::memcpy(
          out_adj_faces, list->adj_faces.data(), list->adj_faces.size() * sizeof(uint32_t));
    }
    return 0;
  });
}

BSW_EXPORT void bsw_occt_edge_list_free(BswOcctEdgeList* list) {
  try {
    delete list;
  } catch (...) {
  }
}

BSW_EXPORT BswOcctFaceList* bsw_occt_inspect_faces(const BswOcctShape* s) {
  return ffi_guard<BswOcctFaceList*>(nullptr, [&]() -> BswOcctFaceList* {
    if (!s || s->shape.IsNull()) {
      set_error("bsw_occt_inspect_faces: null shape");
      return nullptr;
    }
    NCollection_IndexedMap<TopoDS_Shape, TopTools_ShapeMapHasher> face_map;
    TopExp::MapShapes(s->shape, TopAbs_FACE, face_map);

    auto* out = new BswOcctFaceList();
    out->faces.reserve(static_cast<size_t>(face_map.Extent()));

    for (int f_idx = 1; f_idx <= face_map.Extent(); ++f_idx) {
      const TopoDS_Face& face = TopoDS::Face(face_map(f_idx));
      BswOcctFaceRecord rec{};
      rec.face_id = static_cast<uint32_t>(f_idx - 1);
      rec.surface_kind = 5;  // Other
      rec.is_internal = 0;

      GProp_GProps sprops;
      BRepGProp::SurfaceProperties(face, sprops, 1e-7, true);
      rec.area_mm2 = std::isfinite(sprops.Mass()) ? sprops.Mass() : 0.0;

      Bnd_Box box;
      BRepBndLib::AddOptimal(face, box, false, false);
      if (!box.IsVoid()) {
        box.Get(rec.bbox_min[0],
                rec.bbox_min[1],
                rec.bbox_min[2],
                rec.bbox_max[0],
                rec.bbox_max[1],
                rec.bbox_max[2]);
      }

      BRepAdaptor_Surface surf(face, true);
      double u0 = 0.0, u1 = 0.0, v0 = 0.0, v1 = 0.0;
      BRepTools::UVBounds(face, u0, u1, v0, v1);
      rec.u_bounds[0] = u0;
      rec.u_bounds[1] = u1;
      rec.v_bounds[0] = v0;
      rec.v_bounds[1] = v1;

      const double u_mid = 0.5 * (u0 + u1);
      const double v_mid = 0.5 * (v0 + v1);
      gp_Pnt p_mid;
      gp_Vec d1u, d1v;
      surf.D1(u_mid, v_mid, p_mid, d1u, d1v);
      gp_Vec outward_n = d1u.Crossed(d1v);
      if (face.Orientation() == TopAbs_REVERSED) {
        outward_n.Reverse();
      }

      const GeomAbs_SurfaceType stype = surf.GetType();
      if (stype == GeomAbs_Plane) {
        rec.surface_kind = 0;
        const gp_Pln pln = surf.Plane();
        const gp_Pnt orig = pln.Location();
        gp_Dir n = pln.Axis().Direction();
        if (!pln.Position().Direct()) {
          n.Reverse();
        }
        if (face.Orientation() == TopAbs_REVERSED) {
          n.Reverse();
        }
        rec.geom[0] = orig.X();
        rec.geom[1] = orig.Y();
        rec.geom[2] = orig.Z();
        rec.geom[3] = n.X();
        rec.geom[4] = n.Y();
        rec.geom[5] = n.Z();
      } else if (stype == GeomAbs_Cylinder) {
        rec.surface_kind = 1;
        const gp_Cylinder cyl = surf.Cylinder();
        const gp_Pnt orig = cyl.Location();
        const gp_Dir axis = cyl.Axis().Direction();
        gp_Vec radial(orig, p_mid);
        const gp_Vec axis_v(axis);
        radial -= axis_v * radial.Dot(axis_v);
        rec.is_internal = (outward_n.Dot(radial) < 0.0) ? 1 : 0;
        rec.geom[0] = orig.X();
        rec.geom[1] = orig.Y();
        rec.geom[2] = orig.Z();
        rec.geom[3] = axis.X();
        rec.geom[4] = axis.Y();
        rec.geom[5] = axis.Z();
        rec.geom[6] = cyl.Radius();
      } else if (stype == GeomAbs_Cone) {
        rec.surface_kind = 2;
        const gp_Cone cone = surf.Cone();
        const gp_Pnt orig = cone.Location();
        const gp_Dir axis = cone.Axis().Direction();
        gp_Vec radial(orig, p_mid);
        const gp_Vec axis_v(axis);
        radial -= axis_v * radial.Dot(axis_v);
        rec.is_internal = (outward_n.Dot(radial) < 0.0) ? 1 : 0;
        rec.geom[0] = orig.X();
        rec.geom[1] = orig.Y();
        rec.geom[2] = orig.Z();
        rec.geom[3] = axis.X();
        rec.geom[4] = axis.Y();
        rec.geom[5] = axis.Z();
        rec.geom[6] = cone.SemiAngle();
        rec.geom[7] = cone.RefRadius();
      } else if (stype == GeomAbs_Sphere) {
        rec.surface_kind = 3;
        const gp_Sphere sph = surf.Sphere();
        const gp_Pnt c = sph.Location();
        const gp_Vec radial(c, p_mid);
        rec.is_internal = (outward_n.Dot(radial) < 0.0) ? 1 : 0;
        rec.geom[0] = c.X();
        rec.geom[1] = c.Y();
        rec.geom[2] = c.Z();
        rec.geom[3] = sph.Radius();
      } else if (stype == GeomAbs_Torus) {
        rec.surface_kind = 4;
        const gp_Torus tor = surf.Torus();
        const gp_Pnt c = tor.Location();
        const gp_Dir axis = tor.Axis().Direction();
        gp_Vec radial(c, p_mid);
        const gp_Vec axis_v(axis);
        radial -= axis_v * radial.Dot(axis_v);
        if (radial.Magnitude() > Precision::Confusion()) {
          radial.Normalize();
          const gp_Pnt tube_center(c.X() + radial.X() * tor.MajorRadius(),
                                   c.Y() + radial.Y() * tor.MajorRadius(),
                                   c.Z() + radial.Z() * tor.MajorRadius());
          const gp_Vec tube_radial(tube_center, p_mid);
          rec.is_internal = (outward_n.Dot(tube_radial) < 0.0) ? 1 : 0;
        }
        rec.geom[0] = c.X();
        rec.geom[1] = c.Y();
        rec.geom[2] = c.Z();
        rec.geom[3] = axis.X();
        rec.geom[4] = axis.Y();
        rec.geom[5] = axis.Z();
        rec.geom[6] = tor.MajorRadius();
        rec.geom[7] = tor.MinorRadius();
      }

      out->faces.push_back(rec);
    }

    return out;
  });
}

BSW_EXPORT int32_t bsw_occt_face_list_count(const BswOcctFaceList* list, uint32_t* out_count) {
  return ffi_guard<int32_t>(-1, [&]() -> int32_t {
    if (!list) {
      set_error("bsw_occt_face_list_count: null face list");
      return -1;
    }
    if (out_count) {
      *out_count = static_cast<uint32_t>(list->faces.size());
    }
    return 0;
  });
}

BSW_EXPORT int32_t bsw_occt_face_list_copy(const BswOcctFaceList* list,
                                           BswOcctFaceRecord* out_faces) {
  return ffi_guard<int32_t>(-1, [&]() -> int32_t {
    if (!list) {
      set_error("bsw_occt_face_list_copy: null face list");
      return -1;
    }
    if (out_faces && !list->faces.empty()) {
      std::memcpy(out_faces, list->faces.data(), list->faces.size() * sizeof(BswOcctFaceRecord));
    }
    return 0;
  });
}

BSW_EXPORT void bsw_occt_face_list_free(BswOcctFaceList* list) {
  try {
    delete list;
  } catch (...) {
  }
}

BSW_EXPORT int32_t bsw_occt_classify_points(const BswOcctShape* s,
                                            const double* points_3n,
                                            size_t count,
                                            double tol,
                                            int32_t* out_states) {
  return ffi_guard<int32_t>(-1, [&]() -> int32_t {
    if (!s || s->shape.IsNull()) {
      set_error("bsw_occt_classify_points: null shape");
      return -1;
    }
    if (count == 0) {
      return 0;
    }
    if (!points_3n || !out_states) {
      set_error("bsw_occt_classify_points: null input/output buffer");
      return -1;
    }
    if (!is_finite_pos(tol)) {
      set_error("bsw_occt_classify_points: tol must be positive and finite");
      return -1;
    }
    BRepClass3d_SolidClassifier classifier(s->shape);
    for (size_t i = 0; i < count; ++i) {
      const double x = points_3n[i * 3];
      const double y = points_3n[i * 3 + 1];
      const double z = points_3n[i * 3 + 2];
      if (!is_finite_vec3(x, y, z)) {
        set_error("bsw_occt_classify_points: non-finite query point");
        return -1;
      }
      classifier.Perform(gp_Pnt(x, y, z), tol);
      switch (classifier.State()) {
        case TopAbs_IN:
          out_states[i] = 1;
          break;
        case TopAbs_ON:
          out_states[i] = 2;
          break;
        case TopAbs_OUT:
        case TopAbs_UNKNOWN:
        default:
          out_states[i] = 0;
          break;
      }
    }
    return 0;
  });
}
